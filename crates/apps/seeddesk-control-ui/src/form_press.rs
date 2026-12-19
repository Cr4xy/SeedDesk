//! An affirmative answer belongs to the one control the person pressed.
//! A pointer release and the desktop's answer may arrive in either order.

use super::{Action, App, Row};
use seeddesk_app_window::shell::{PressId, PressUnasked};

pub(super) struct PersonalPress {
    row: Row,
    origin: Origin,
    activated: bool,
}

enum Origin {
    Unasked,
    Waiting(PressId),
    Personal,
}

impl App {
    /// The desktop answers independently of the form worker. Keep its
    /// refusal across identical refreshes until a new action or view.
    pub fn show_press_refusal(&mut self, message: &'static str) {
        self.press_notice = Some(message);
    }

    pub(super) fn begin_personal_press(&mut self, index: usize, activated: bool) {
        let row = &self.view.rows[index];
        if row.personal && row.kind.pressable() && self.enabled(row) {
            self.personal = Some(PersonalPress {
                row: row.clone(),
                origin: Origin::Unasked,
                activated,
            });
        }
    }

    /// In the same callback as the key or button press, ask the desktop
    /// for its origin. No other input may take the place of this press.
    pub fn ask_personal_press(
        &mut self,
        ask: impl FnOnce() -> Result<PressId, PressUnasked>,
    ) -> Result<(), PressUnasked> {
        if let Some(pending) = &mut self.personal {
            if matches!(pending.origin, Origin::Unasked) {
                match ask() {
                    Ok(id) => pending.origin = Origin::Waiting(id),
                    Err(reason) => {
                        self.personal = None;
                        return Err(reason);
                    }
                }
            }
        }
        Ok(())
    }

    /// Return true if this answer refused a current request, so the
    /// enclosing window can explain what happened.
    pub fn personal_press_answered(&mut self, press: PressId, persons: bool) -> bool {
        let Some(pending) = &mut self.personal else {
            return false;
        };
        if !matches!(pending.origin, Origin::Waiting(id) if id == press) {
            return false;
        }
        if !persons {
            self.personal = None;
            return true;
        }
        pending.origin = Origin::Personal;
        self.finish_personal_press();
        false
    }

    pub(super) fn release_personal_press(&mut self, index: usize) {
        if let Some(pending) = &mut self.personal {
            if pending.row == self.view.rows[index] {
                pending.activated = true;
                self.finish_personal_press();
            }
        }
    }

    fn finish_personal_press(&mut self) {
        let Some(press) = self.personal.take() else {
            return;
        };
        if !press.activated || !matches!(press.origin, Origin::Personal) {
            self.personal = Some(press);
            return;
        }
        if self.leaving.asking()
            || self.focus.as_ref() != Some(&press.row.id)
            || !self.enabled(&press.row)
            || !self
                .layout()
                .iter()
                .any(|(i, _)| self.view.rows[*i] == press.row)
        {
            return;
        }
        let id = press.row.action_id.unwrap_or(press.row.id);
        let fields = self.activation_fields();
        self.send(Action::Activate { id, fields });
    }
}
