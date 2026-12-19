//! Plain presses reach the window first and start text selection only if ignored (untaken and no
//! redraw requested), whereas Alt+press always selects and an ignored right-click on a control
//! opens a copy menu.
//! While dragging, the window holds its initial frame still with overlay highlights until release,
//! then drops the selection if the underlying text changed.

use super::*;
use crate::geom::Rect;
use crate::menu::{self, Anchor, Item, MenuStyle, Placed, Row};
use crate::text::Text;
use seeddesk_ui::shown_text::{Area, ShownText, TextSelection};

/// How far, in logical pixels, a press may wander and still be a click.
const CLICK_SLACK: f32 = 4.0;

/// How strongly the selection is laid over a held frame, whose glyphs it
/// cannot go behind.
pub(super) const HELD_HIGHLIGHT: f64 = 0.45;

/// The frame a window holds still on while a selection's press is held.
#[derive(Default)]
pub(super) struct Hold {
    /// The pixels the window showed when the press began, once a frame has
    /// been needed. Nothing when there was no frame to keep, which leaves
    /// the window painting as usual.
    pub(super) snapshot: Option<Vec<u8>>,
    /// The window could not hold still, having no frame or another size.
    pub(super) given_up: bool,
    /// The selection the last held frame showed, in buffer pixels.
    pub(super) laid: Vec<Rect>,
    /// Whether a held frame was drawn, which the release has to paint over.
    pub(super) painted: bool,
}

pub(super) struct CopyMenu {
    text: String,
    rows: Vec<Row<()>>,
    placed: Placed,
    lit: Option<usize>,
    pressed: bool,
}

#[derive(Default)]
pub(super) struct WindowText {
    pub(super) shown: ShownText,
    pub(super) selection: TextSelection,
    /// The press the selection holds reached the window first, which is
    /// then owed its release.
    delivered: bool,
    /// How many times the window asked to be drawn again, which says whether
    /// it reacted to a press.
    pub(super) asked: u64,
    pub(super) hold: Option<Hold>,
    pub(super) copy_menu: Option<CopyMenu>,
}

impl WindowText {
    /// The highlights the next frame lays behind the selected lines.
    pub(super) fn highlights(&self) -> Vec<(u64, std::ops::Range<usize>)> {
        self.selection.highlights(&self.shown)
    }

    /// The selection to lay over a held frame, in buffer pixels.
    pub(super) fn overlay(&self) -> Vec<Rect> {
        self.selection
            .ranges(&self.shown)
            .into_iter()
            .flat_map(|(i, range)| self.shown.lines()[i].rectangles(range))
            .map(|area| Rect::new(area.x, area.y, area.width, area.height))
            .collect()
    }

    pub(super) fn paint_menu(&self, canvas: &mut crate::canvas::Canvas<'_>, text: &Text) {
        if let Some(open) = &self.copy_menu {
            text.set_scale(canvas.scale());
            let pressed = open.lit.filter(|_| open.pressed);
            menu::paint(
                canvas,
                text,
                &open.placed,
                &open.rows,
                open.lit,
                pressed,
                &MenuStyle::standard(),
                1.0,
            );
        }
    }

    pub(super) fn painted(&mut self, repaint: Damage, scale: i32, drawn: ShownText) {
        let shown = match repaint {
            Damage::Area(area) => {
                let device = Area::new(
                    area.x * scale,
                    area.y * scale,
                    area.width * scale,
                    area.height * scale,
                );
                self.shown.repainted(device, drawn)
            }
            Damage::Nothing | Damage::Everything => drawn,
        };
        let before = std::mem::replace(&mut self.shown, shown);
        self.selection.follow(&before, &self.shown);
    }
}

fn logical(area: Area, scale: i32) -> Option<Rect> {
    if area.is_empty() {
        return None;
    }
    let scale = scale.max(1);
    let x = area.x.div_euclid(scale);
    let y = area.y.div_euclid(scale);
    let right = (area.right() + scale - 1).div_euclid(scale);
    let bottom = (area.bottom() + scale - 1).div_euclid(scale);
    Some(Rect::new(x, y, right - x, bottom - y))
}

impl<A: Application> Shell<A> {
    /// Give the window's text selection what is its before the window sees
    /// it: a press with Alt on any text, and the motion and release of a
    /// press the selection holds. Answers whether the selection took it.
    pub(super) fn select_text(&mut self, window: WindowId, event: &PointerEvent) -> bool {
        if let Some(taken) = self.copy_menu_pointer(window, event) {
            return taken;
        }
        let alt = self.desk.modifiers.alt;
        let held = self
            .desk
            .state(window)
            .is_some_and(|state| state.text.selection.is_held());
        match event.kind {
            PointerEventKind::Press {
                button: BTN_LEFT, ..
            } if alt => self.change_selection(window, event, |text, at, now, slack| {
                let taken = text.selection.press(&text.shown, at, true, now, slack);
                text.delivered = false;
                text.hold = taken.then(Hold::default);
                taken
            }),
            PointerEventKind::Motion { .. } if held => {
                self.change_selection(window, event, |text, at, _, slack| {
                    text.selection.drag(&text.shown, at, slack);
                    true
                })
            }
            PointerEventKind::Release {
                button: BTN_LEFT, ..
            } if held => {
                let mut delivered = false;
                self.change_selection(window, event, |text, _, _, _| {
                    text.selection.release(&text.shown);
                    delivered = std::mem::take(&mut text.delivered);
                    true
                });
                self.let_go(window);
                // The window had the press, so it has the release too.
                if delivered {
                    self.deliver_pointer(window, event);
                }
                true
            }
            _ => false,
        }
    }

    /// A plain press the window has had. One it ignored — nothing took it and
    /// it asked for no redraw — starts selecting the text under it; one it
    /// reacted to is the window's alone and ends any selection.
    pub(super) fn select_after(&mut self, window: WindowId, event: &PointerEvent, reacted: bool) {
        match event.kind {
            PointerEventKind::Press {
                button: BTN_LEFT, ..
            } => {
                self.change_selection(window, event, |text, at, now, slack| {
                    if reacted {
                        text.selection.clear();
                    } else {
                        text.delivered = text.selection.press(&text.shown, at, false, now, slack);
                        text.hold = text.delivered.then(Hold::default);
                    }
                    true
                });
            }
            PointerEventKind::Press {
                button: BTN_RIGHT, ..
            } if !reacted => self.offer_copy(window, event.position),
            _ => {}
        }
    }

    /// The selection's press ended: the window stops holding still, and what
    /// it drew meanwhile is painted, over the whole frame where a held frame
    /// stood in for it.
    fn let_go(&mut self, window: WindowId) {
        let Some(state) = self.desk.state_mut(window) else {
            return;
        };
        if state.text.hold.take().is_some_and(|hold| hold.painted) {
            state.changed(Damage::Everything);
        }
        state.due.change();
    }

    /// A right click the window ignored at `position`: on a control with
    /// text, open the menu that copies it.
    fn offer_copy(&mut self, window: WindowId, position: (f64, f64)) {
        let _appearance = self.desk.card_appearance(window);
        let Some(state) = self.desk.state_mut(window) else {
            return;
        };
        let scale = state.scale.max(1) as f32;
        let Some(copied) = state
            .text
            .shown
            .control_text_at(position.0 as f32 * scale, position.1 as f32 * scale)
        else {
            return;
        };
        let rows = vec![Row::Item(Item::new(
            (),
            crate::localization::text("Copy text"),
        ))];
        let placed = menu::layout(
            &rows,
            Anchor::Point(position.0.floor() as i32, position.1.floor() as i32),
            Rect::new(0, 0, state.size.0, state.size.1),
            state.commands.text(),
            &MenuStyle::standard(),
        );
        let panel = placed.panel;
        state.text.copy_menu = Some(CopyMenu {
            text: copied,
            rows,
            placed,
            lit: None,
            pressed: false,
        });
        self.desk.damage(window, Damage::Area(panel));
    }

    /// The pointer while the Copy text menu is open: the menu's when it is
    /// on it, and a press anywhere else puts the menu away and then means
    /// what it would have meant. Nothing when no menu is open.
    fn copy_menu_pointer(&mut self, window: WindowId, event: &PointerEvent) -> Option<bool> {
        let state = self.desk.state_mut(window)?;
        let open = state.text.copy_menu.as_mut()?;
        let (x, y) = event.position;
        let on = open.placed.holds(x, y);
        let item = open.placed.item_at(&open.rows, x, y);
        let panel = open.placed.panel;
        let mut copied = None;
        let mut close = false;
        let taken = match event.kind {
            PointerEventKind::Press { .. } => {
                open.pressed = item.is_some();
                close = !on;
                on
            }
            PointerEventKind::Release { .. } if open.pressed => {
                if item.is_some() {
                    copied = Some(std::mem::take(&mut open.text));
                    close = true;
                }
                open.pressed = false;
                true
            }
            PointerEventKind::Leave { .. } => false,
            _ => on,
        };
        let lit = if matches!(event.kind, PointerEventKind::Leave { .. }) {
            None
        } else {
            item
        };
        let changed = open.lit != lit;
        open.lit = lit;
        if close {
            state.text.copy_menu = None;
        }
        if close || changed {
            self.desk.damage(window, Damage::Area(panel));
        }
        if let Some(copied) = copied {
            self.desk.input.clipboard.copy(copied);
        }
        Some(taken)
    }

    /// A key while the Copy text menu is open: Escape puts it away and Enter
    /// copies. Answers whether the key was the menu's.
    pub(super) fn copy_menu_key(&mut self, window: WindowId, key: &Key<'_>) -> bool {
        let Some(state) = self.desk.state_mut(window) else {
            return false;
        };
        let Some(open) = state.text.copy_menu.as_mut() else {
            return false;
        };
        let keysym = key.event.keysym;
        let copied = if keysym == Keysym::Return || keysym == Keysym::KP_Enter {
            Some(std::mem::take(&mut open.text))
        } else if keysym == Keysym::Escape {
            None
        } else {
            return false;
        };
        let panel = open.placed.panel;
        state.text.copy_menu = None;
        self.desk.damage(window, Damage::Area(panel));
        if let Some(copied) = copied {
            self.desk.input.clipboard.copy(copied);
        }
        true
    }

    /// Change the selection of `window` for `event` through `change`, and
    /// repaint every line that was or is now selected.
    fn change_selection(
        &mut self,
        window: WindowId,
        event: &PointerEvent,
        change: impl FnOnce(&mut WindowText, (f32, f32), Instant, f32) -> bool,
    ) -> bool {
        let now = self
            .desk
            .input
            .event_at()
            .unwrap_or_else(|| self.desk.now());
        let Some(state) = self.desk.state_mut(window) else {
            return false;
        };
        let scale = state.scale.max(1);
        let at = (
            event.position.0 as f32 * scale as f32,
            event.position.1 as f32 * scale as f32,
        );
        let text = &mut state.text;
        let before = text.selection.area(&text.shown);
        let taken = change(text, at, now, CLICK_SLACK * scale as f32);
        let after = text.selection.area(&text.shown);
        if let Some(area) = logical(before.union(after), scale) {
            self.desk.damage(window, Damage::Area(area));
        }
        taken
    }

    pub(super) fn copy_selected_text(&mut self, window: WindowId, key: &Key<'_>) -> bool {
        let copy = crate::field_input::key(key.command_keysym(), key.modifiers)
            == Some(seeddesk_ui::TextFieldKey::Copy)
            && seeddesk_ui::text_field_command(seeddesk_ui::TextFieldKey::Copy, key.modifiers)
                == Some(seeddesk_ui::TextFieldCommand::Copy);
        if !copy {
            return false;
        }
        let Some(copied) = self
            .desk
            .state(window)
            .and_then(|state| state.text.selection.text(&state.text.shown))
        else {
            return false;
        };
        self.desk.input.clipboard.copy(copied);
        true
    }

    /// The pointer's shape over `window` at `position`: the text cursor over
    /// text a press would select, while the window asks for no other shape.
    pub(super) fn text_cursor(
        &self,
        window: WindowId,
        position: (f64, f64),
        shape: CursorShape,
    ) -> CursorShape {
        if shape != CursorShape::Default {
            return shape;
        }
        let Some(state) = self.desk.state(window) else {
            return shape;
        };
        let scale = state.scale.max(1) as f32;
        let at = (position.0 as f32 * scale, position.1 as f32 * scale);
        if state.text.selection.is_held()
            || TextSelection::over_text(&state.text.shown, at.0, at.1, self.desk.modifiers.alt)
        {
            CursorShape::Text
        } else {
            shape
        }
    }
}

#[cfg(test)]
#[path = "text_selection_tests.rs"]
mod tests;
