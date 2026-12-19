//! Global selection over frame-recorded lines (paint/shown_text.rs), classified via
//! ClickTarget::text_role: Plain (plain drag if unclaimed), Control (Alt+drag or context copy), Own
//! (excluded).
//! Freezes the paint clock and withholds frames altering selected lines while pressed; drops
//! changed selections on release rather than copying stale text.

use super::*;
use crate::ui::paint::shown_text::{Drawn, Recorded};
use crate::{header_drag_area, vm_screen_header_drag_area, TextMenu, TextMenuItem, TextRole};
use seeddesk_ui::shown_text::{Area as ShownArea, Released, ShownText, TextSelection};
use std::collections::HashMap;

/// How far, in logical pixels, a press may wander and still be a click.
const CLICK_SLACK: f32 = 4.0;

/// The group the text of a control asked for its text is recorded under.
const ASKED_CONTROL: u64 = 1;

#[derive(Default)]
pub(crate) struct WindowText {
    recorded: Recorded,
    /// What the selection reads: the recorded lines, with control text marked
    /// and own text left out while a selection is being made.
    pub(super) shown: ShownText,
    roles: HashMap<u64, TextRole>,
    pub(super) selection: TextSelection,
    /// The press the selection holds reached the window first, which is then
    /// owed its release.
    delivered: bool,
    painted_now: u64,
    /// The paint clock frames stand still at while the button is held.
    held_now: Option<u64>,
    /// A frame that would have changed selected text was not presented.
    withheld: bool,
    /// The size and scale the last presented frame was drawn at.
    geometry: (u32, u32, u32),
    /// The behaviour instant input time zero stands for.
    epoch: Option<Instant>,
}

impl WindowText {
    pub(super) fn highlights(&self) -> Vec<(u64, std::ops::Range<usize>)> {
        self.selection.highlights(&self.shown)
    }

    pub(super) fn paint_now(&mut self, now: u64) -> u64 {
        let now = self.held_now.unwrap_or(now);
        self.painted_now = now;
        now
    }

    /// The behaviour instant of an input event's millisecond time, so
    /// successive presses count as a double or triple click exactly as the
    /// window's other presses do.
    fn instant(&mut self, time: u32) -> Instant {
        let epoch = *self
            .epoch
            .get_or_insert_with(seeddesk_core::clock::behaviour);
        epoch + Duration::from_millis(u64::from(time))
    }
}

impl Mutator {
    /// What a press at `position` reaches, as text: what the target under it
    /// says, and control text wherever a press there moves the window.
    pub(super) fn text_role_at(&self, position: (f64, f64)) -> TextRole {
        self.text_role_of(self.resolve_click_target(position), position)
    }

    fn text_role_of(&self, target: Option<ClickTarget>, position: (f64, f64)) -> TextRole {
        if let Some(target) = target {
            return target.text_role();
        }
        let header = if self.vm_screen_window.is_some() {
            vm_screen_header_drag_area(self.width)
        } else {
            header_drag_area(self.sidebar_width, self.width)
        };
        if header.contains(position.0, position.1) {
            TextRole::Control
        } else {
            TextRole::Plain
        }
    }

    /// A pointer position in the record's buffer pixels.
    fn shown_at(&self, position: (f64, f64)) -> (f32, f32) {
        (
            (position.0 * f64::from(self.scale)) as f32,
            (position.1 * f64::from(self.scale)) as f32,
        )
    }

    /// The record as the selection reads it. While `classified`, every line
    /// is asked what it is: control text is marked as such and own text is
    /// left out.
    fn shown_text_of(&mut self, recorded: &Recorded, classified: bool) -> ShownText {
        let mut shown = ShownText::default();
        if classified {
            let scale = f64::from(self.scale.max(f32::MIN_POSITIVE));
            let mut roles = HashMap::with_capacity(self.shown_text.roles.len());
            for line in recorded.lines() {
                let key = line.key();
                let role = match self.shown_text.roles.get(&key) {
                    Some(role) => *role,
                    None => {
                        let bounds = line.bounds();
                        self.text_role_at((
                            (f64::from(bounds.x) + f64::from(bounds.width) / 2.0) / scale,
                            (f64::from(bounds.y) + f64::from(bounds.height) / 2.0) / scale,
                        ))
                    }
                };
                roles.insert(key, role);
            }
            self.shown_text.roles = roles;
        }
        for drawn in &recorded.drawn {
            match drawn {
                Drawn::Line(line) => {
                    let role = if classified {
                        self.shown_text.roles.get(&line.key()).copied()
                    } else {
                        None
                    };
                    match role {
                        Some(TextRole::Own) => {}
                        role => {
                            let mut line = line.clone();
                            line.control = role == Some(TextRole::Control);
                            shown.record(line);
                        }
                    }
                }
                Drawn::Cover(area) => shown.cover(*area),
            }
        }
        shown.finish();
        shown
    }

    /// Records frame text; returns false to withhold presentation if a held selection's lines
    /// changed.
    pub(super) fn take_shown_text(&mut self, recorded: Recorded) -> bool {
        // A window drawn at another size has to be shown at it: what was
        // selected is no longer where it was, and the selection goes.
        let geometry = (self.width, self.height, self.scale.to_bits());
        if std::mem::replace(&mut self.shown_text.geometry, geometry) != geometry
            && self.shown_text.selection.is_held()
        {
            self.shown_text.selection.clear();
            self.shown_text.held_now = None;
        }
        if self.shown_text.selection.is_held() {
            let next = self.shown_text_of(&recorded, true);
            let holds = self
                .shown_text
                .selection
                .ranges(&self.shown_text.shown)
                .iter()
                .all(|(i, _)| {
                    let key = self.shown_text.shown.lines()[*i].key();
                    next.lines().iter().any(|line| line.key() == key)
                });
            if !holds {
                self.shown_text.withheld = true;
                return false;
            }
            self.shown_text.shown = next;
            self.shown_text.recorded = recorded;
            return true;
        }
        let next = self.shown_text_of(&recorded, false);
        let before = std::mem::replace(&mut self.shown_text.shown, next);
        let highlights = self.shown_text.selection.highlights(&before);
        self.shown_text
            .selection
            .follow(&before, &self.shown_text.shown);
        if self.shown_text.highlights() != highlights {
            self.frames.invalidate();
        }
        self.shown_text.recorded = recorded;
        true
    }

    pub(super) fn clear_shown_text_selection(&mut self) -> bool {
        let cleared = self.shown_text.selection.clear();
        if cleared {
            self.frames.invalidate();
        }
        cleared
    }

    /// A primary press with Alt held over any text but a field's or a view's
    /// own: the selection's alone, which the window never sees. Answers
    /// whether it took the press.
    pub(super) fn press_shown_text_with_alt(&mut self, position: (f64, f64), time: u32) -> bool {
        if !self.modifiers.alt || self.text_role_at(position) == TextRole::Own {
            return false;
        }
        let taken = self.press_shown_text(position, time, true);
        if taken {
            self.shown_text.delivered = false;
        }
        taken
    }

    /// A plain primary press the window has had. One that reached nothing —
    /// no control took it, it started no gesture of its own and changed
    /// nothing — starts selecting the plain text under it.
    pub(super) fn select_after_press(
        &mut self,
        position: (f64, f64),
        time: u32,
        target: Option<ClickTarget>,
        revision: u64,
    ) {
        if self.pointer_drag.is_some()
            || self.frames.revision() != revision
            || self.text_role_of(target, position) != TextRole::Plain
        {
            return;
        }
        if self.press_shown_text(position, time, false) {
            self.shown_text.delivered = true;
        }
    }

    fn press_shown_text(&mut self, position: (f64, f64), time: u32, controls: bool) -> bool {
        let recorded = std::mem::take(&mut self.shown_text.recorded);
        self.shown_text.shown = self.shown_text_of(&recorded, true);
        self.shown_text.recorded = recorded;
        let at = self.shown_at(position);
        let now = self.shown_text.instant(time);
        let slack = CLICK_SLACK * self.scale;
        let text = &mut self.shown_text;
        if !text.selection.press(&text.shown, at, controls, now, slack) {
            return false;
        }
        text.held_now = Some(text.painted_now);
        self.clear_other_selections();
        self.pointer_drag = Some(DragTarget::ShownText);
        self.frames.invalidate();
        true
    }

    /// One selection stands at a time: the one a press starts here takes it
    /// over from the conversation, the cards, the panels and the fields,
    /// without moving any field's caret.
    fn clear_other_selections(&mut self) {
        if let Some(index) = self.active_chat {
            let chat = &mut self.chats[index].chat;
            chat.selection = None;
            chat.plan_selection = None;
            chat.input.collapse_selection();
        }
        if let Some(find) = self.find.as_mut() {
            find.query.collapse_selection();
        }
        if let Some(panel) = self.active_question_panel_mut() {
            panel.selection = None;
        }
        self.worktree_path_selection = None;
        self.settings.selection = None;
        self.settings.path_editor.collapse_selection();
        if let Some(detail) = self.manager_detail.as_mut() {
            detail.selection = None;
        }
        if let Some(panel) = self.changed_files.as_mut() {
            panel.selection = None;
        }
        if let Some(panel) = self.plan_view.as_mut() {
            panel.selection = None;
        }
        if let Some(panel) = self.wishlist.as_mut() {
            panel.selection = None;
        }
    }

    pub(super) fn drag_shown_text(&mut self, position: (f64, f64)) {
        let at = self.shown_at(position);
        let slack = CLICK_SLACK * self.scale;
        let text = &mut self.shown_text;
        if text.selection.drag(&text.shown, at, slack) {
            self.frames.invalidate();
        }
    }

    /// The press the selection held ended. Answers whether the window had
    /// that press, and so is owed its release.
    pub(super) fn release_shown_text(&mut self) -> bool {
        let text = &mut self.shown_text;
        let released = text.selection.release(&text.shown);
        text.held_now = None;
        text.withheld = false;
        self.frames.invalidate();
        let delivered = std::mem::take(&mut self.shown_text.delivered);
        if matches!(released, Released::Chose { .. }) {
            let _ = diagnostic_line("mutator_text_selected\n".to_owned());
        }
        delivered
    }

    pub(super) fn shown_text_holds_undelivered_press(&self) -> bool {
        matches!(self.pointer_drag, Some(DragTarget::ShownText)) && !self.shown_text.delivered
    }

    /// Handle keyboard input for an active selection: Ctrl+C copies, while Escape or any
    /// non-modifier key dismisses it so a subsequent field selection wins Ctrl+C.
    pub(super) fn shown_text_key(&mut self, event: &KeyEvent) -> bool {
        if self.shown_text.selection.is_empty(&self.shown_text.shown) {
            return false;
        }
        if mutator_text_field_command(event.keysym, self.modifiers) == Some(TextFieldCommand::Copy)
        {
            if let Some(text) = self
                .shown_text
                .selection
                .text(&self.shown_text.shown)
                .filter(|text| !text.is_empty())
            {
                let _ = diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", text.len()));
                self.set_clipboard(text);
                return true;
            }
            return false;
        }
        if is_modifier_key(event.keysym) {
            return false;
        }
        self.clear_shown_text_selection();
        event.keysym == Keysym::Escape
    }

    /// Whether the pointer over `position` shows the text cursor: over text a
    /// press there would select, or anywhere while a selection is being made.
    pub(super) fn over_shown_text(
        &self,
        position: (f64, f64),
        target: Option<ClickTarget>,
    ) -> bool {
        if matches!(self.pointer_drag, Some(DragTarget::ShownText)) {
            return true;
        }
        let at = self.shown_at(position);
        if self.shown_text.shown.line_at(at.0, at.1).is_none() {
            return false;
        }
        match self.text_role_of(target, position) {
            TextRole::Plain => self.pointer_drag.is_none(),
            TextRole::Control => self.modifiers.alt,
            TextRole::Own => false,
        }
    }

    /// Collect all lines drawn inside a secondary-clicked control using selection copy rules,
    /// preserving untruncated full text for shortened values.
    /// Title-bar text (window-drag area with no control bounds) falls back to copying only the
    /// single line under the pointer.
    pub(super) fn control_text_at(&mut self, position: (f64, f64)) -> Option<String> {
        let target = self.click_target(position);
        if self.text_role_of(target, position) != TextRole::Control {
            return None;
        }
        let area = target.map_or(Area::default(), |target| {
            self.widget_target_geometry(
                target,
                position,
                i32::try_from(self.width).unwrap_or(i32::MAX),
                i32::try_from(self.height).unwrap_or(i32::MAX),
            )
            .2
        });
        let scale = self.scale;
        let device = |value: i32| (value as f32 * scale).round() as i32;
        let area = ShownArea::new(
            device(area.x),
            device(area.y),
            device(area.x + area.width) - device(area.x),
            device(area.y + area.height) - device(area.y),
        );
        let recorded = std::mem::take(&mut self.shown_text.recorded);
        let mut shown = self.shown_text_of(&recorded, true);
        self.shown_text.recorded = recorded;
        let at = self.shown_at(position);
        if area.width > 1 && area.height > 1 {
            // Relies on control area being recorded after the lines inside it.
            let mut grouped = ShownText::default();
            for drawn in &self.shown_text.recorded.drawn {
                match drawn {
                    Drawn::Line(line) => {
                        if self.shown_text.roles.get(&line.key()) == Some(&TextRole::Own) {
                            continue;
                        }
                        let bounds = line.bounds();
                        let (x, y) = (bounds.x + bounds.width / 2, bounds.y + bounds.height / 2);
                        let mut line = line.clone();
                        line.control = true;
                        if x >= area.x && x < area.right() && y >= area.y && y < area.bottom() {
                            line.group = ASKED_CONTROL;
                        }
                        grouped.record(line);
                    }
                    Drawn::Cover(cover) => grouped.cover(*cover),
                }
            }
            grouped.control_area(area, ASKED_CONTROL);
            grouped.finish();
            shown = grouped;
        }
        shown.control_text_at(at.0, at.1)
    }
}

impl Mutator {
    pub(super) fn open_text_menu(&mut self, text: String, position: (f64, f64)) {
        let at = (
            position.0.floor().clamp(0.0, f64::from(i32::MAX)) as i32,
            position.1.floor().clamp(0.0, f64::from(i32::MAX)) as i32,
        );
        let menu = TextMenu { text, at };
        let _ = diagnostic_line(format!(
            "mutator_text_menu_opened bytes={} {}\n",
            menu.text.len(),
            text_menu_layout(&menu, self.width, self.height)
                .items
                .iter()
                .map(|(item, area)| format!(
                    "{}={},{},{},{}",
                    item.diagnostic_name(),
                    area.x,
                    area.y,
                    area.width,
                    area.height
                ))
                .collect::<Vec<_>>()
                .join(" ")
        ));
        self.text_menu = Some(menu);
        self.frames.invalidate();
    }

    pub(super) fn close_text_menu(&mut self) -> bool {
        let closed = self.text_menu.take().is_some();
        if closed {
            self.frames.invalidate();
        }
        closed
    }

    pub(super) fn copy_menu_text(&mut self, text: Option<String>) {
        if let Some(text) = text {
            let _ = diagnostic_line(format!("mutator_clipboard_copy bytes={}\n", text.len()));
            self.set_clipboard(text);
        }
    }

    pub(super) fn act_on_text_menu(&mut self, item: TextMenuItem) {
        let Some(menu) = self.text_menu.take() else {
            return;
        };
        self.frames.invalidate();
        match item {
            TextMenuItem::CopyText => {
                let _ = diagnostic_line(format!(
                    "mutator_clipboard_copy bytes={}\n",
                    menu.text.len()
                ));
                self.set_clipboard(menu.text);
            }
        }
    }
}

fn is_modifier_key(keysym: Keysym) -> bool {
    matches!(
        keysym,
        Keysym::Shift_L
            | Keysym::Shift_R
            | Keysym::Control_L
            | Keysym::Control_R
            | Keysym::Alt_L
            | Keysym::Alt_R
            | Keysym::Meta_L
            | Keysym::Meta_R
            | Keysym::Super_L
            | Keysym::Super_R
            | Keysym::Hyper_L
            | Keysym::Hyper_R
            | Keysym::ISO_Level3_Shift
            | Keysym::ISO_Level5_Shift
            | Keysym::Caps_Lock
            | Keysym::Num_Lock
    )
}
