//! The access boxes of the Properties dialog: derives display state from PermissionView on layout/draw with no cached
//! copy, so late worker replies cannot show stale state and UI never touches the filesystem.
use super::*;
use crate::explorer_locale as ui;

/// The nine basic access bits in the order the grid shows them: owner, group
/// and others down, read, write and execute across.
pub const PERMISSION_BITS: [u32; 9] = [
    0o400, 0o200, 0o100, 0o040, 0o020, 0o010, 0o004, 0o002, 0o001,
];
pub const PERMISSION_CLASSES: [&str; 3] = [
    "permissions.class.owner",
    "permissions.class.group",
    "permissions.class.others",
];
pub const PERMISSION_COLUMNS: [&str; 3] = [
    "permissions.bit.read",
    "permissions.bit.write",
    "permissions.bit.execute",
];
pub(super) const FIRST_PERMISSION: u32 = 0o400;
/// The special bits, which are shown and never changed here.
const SPECIAL_BITS: [(u32, &str); 3] = [
    (0o4000, "permissions.special.setuid"),
    (0o2000, "permissions.special.setgid"),
    (0o1000, "permissions.special.sticky"),
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PermissionPresentation {
    /// Current access and special bits, in that order.
    pub facts: [String; 2],
    /// What Apply would set, special bits included. Empty while nothing has
    /// been read to change.
    pub draft: String,
    pub note: Option<String>,
    pub complaint: Option<String>,
}

/// `rwxr-x---` with the special bits where `ls` shows them.
fn symbolic(mode: u32) -> String {
    let mut out = String::with_capacity(9);
    for (shift, special, mark) in [(6, 0o4000, 's'), (3, 0o2000, 's'), (0, 0o1000, 't')] {
        let bits = (mode >> shift) & 0o7;
        out.push(if bits & 0o4 != 0 { 'r' } else { '-' });
        out.push(if bits & 0o2 != 0 { 'w' } else { '-' });
        out.push(match (bits & 0o1 != 0, mode & special != 0) {
            (true, true) => mark,
            (false, true) => mark.to_ascii_uppercase(),
            (true, false) => 'x',
            (false, false) => '-',
        });
    }
    out
}

pub(super) fn access(mode: u32) -> String {
    format!("{} ({:04o})", symbolic(mode), mode & 0o7777)
}

fn special(mode: u32) -> String {
    let names: Vec<&str> = SPECIAL_BITS
        .iter()
        .filter(|(bit, _)| mode & bit != 0)
        .map(|(_, key)| ui::text(key))
        .collect();
    if names.is_empty() {
        ui::text("permissions.value.none").to_owned()
    } else {
        ui::format("permissions.special.kept", &[("bits", &names.join(", "))])
    }
}

fn fact(label: &str, value: &str) -> String {
    ui::format(
        "permissions.fact",
        &[("label", ui::text(label)), ("value", value)],
    )
}

impl App {
    pub const PERMISSIONS_ACTION: crate::widget::WidgetSource = crate::widget_source!(Action);

    pub(super) fn permissions_applying(&self) -> bool {
        self.file_permissions()
            .is_some_and(|view| view.phase == PermissionPhase::Applying)
    }

    fn permission_apply_ready(&self) -> bool {
        self.file_permissions_editable()
            && self.file_permissions().is_some_and(|view| {
                view.draft_mode.is_some_and(|draft| {
                    draft & !0o777 == 0
                        && view
                            .details()
                            .is_some_and(|details| details.mode & 0o777 != draft)
                })
            })
    }

    /// Whether one of the dialog's controls can be used, before the shared
    /// guard for controls an automatic change moved is asked.
    pub(super) fn permission_control_enabled(&self, target: Target) -> bool {
        let Some(dialog) = &self.dialog else {
            return false;
        };
        match target {
            Target::DialogButton(index) if Some(index) == dialog.confirm_index() => {
                self.permission_apply_ready()
            }
            Target::DialogButton(index) if Some(index) == dialog.alternative_index() => {
                self.properties_alternative_ready()
            }
            Target::DialogButton(_) => !self.permissions_applying(),
            Target::PermissionBit(_) => self.file_permissions_editable(),
            _ => true,
        }
    }

    pub fn permission_bit_on(&self, bit: u32) -> bool {
        self.file_permissions()
            .and_then(|view| view.draft_mode)
            .is_some_and(|draft| draft & bit != 0)
    }

    pub fn permission_focus(&self) -> Option<u32> {
        self.dialog
            .as_ref()
            .filter(|_| self.properties_show_access())
            .map(|dialog| dialog.permission_focus)
    }

    /// A press on one box: it is checked against the guard first, because a
    /// box that just became usable takes no pointer input for a moment.
    pub(super) fn press_permission_bit(&mut self, bit: u32) {
        if self.dialog_control_enabled(Target::PermissionBit(bit)) {
            self.flip_permission_bit(bit);
        }
    }

    fn flip_permission_bit(&mut self, bit: u32) {
        let Some(draft) = self.file_permissions().and_then(|view| view.draft_mode) else {
            return;
        };
        if self.set_file_permissions_draft(draft ^ bit) {
            if let Some(dialog) = &mut self.dialog {
                dialog.permission_focus = bit;
            }
        }
    }

    pub(super) fn apply_permissions_draft(&mut self) {
        if !self.permission_apply_ready() {
            return;
        }
        if let Some(draft) = self.file_permissions().and_then(|view| view.draft_mode) {
            self.apply_file_permissions(draft);
        }
    }

    pub(super) fn permission_key(&mut self, key: Key, modifiers: TextFieldModifiers) -> bool {
        if modifiers.control || modifiers.alt || modifiers.logo {
            return false;
        }
        let focus = self.permission_focus().unwrap_or(FIRST_PERMISSION);
        let place = PERMISSION_BITS
            .iter()
            .position(|bit| *bit == focus)
            .unwrap_or(0);
        let (row, column) = (place / 3, place % 3);
        let next = match key {
            Key::Escape => {
                self.cancel_dialog();
                return true;
            }
            Key::Enter => {
                self.confirm_dialog();
                return true;
            }
            // The keys reach the box they are on even while the pointer's
            // guard holds it: only pointer input waits for a moved control.
            Key::Space => {
                if self.permission_control_enabled(Target::PermissionBit(focus)) {
                    self.flip_permission_bit(focus);
                }
                return true;
            }
            Key::Home => {
                self.scroll_by(isize::MIN);
                return true;
            }
            Key::End => {
                self.scroll_by(isize::MAX);
                return true;
            }
            Key::PageUp | Key::PageDown => {
                self.scroll_by(if key == Key::PageDown { 3 } else { -3 });
                return true;
            }
            Key::Left => row * 3 + column.saturating_sub(1),
            Key::Right => row * 3 + (column + 1).min(2),
            Key::Up => row.saturating_sub(1) * 3 + column,
            Key::Down => (row + 1).min(2) * 3 + column,
            Key::Tab if modifiers.shift => (place + 8) % 9,
            Key::Tab => (place + 1) % 9,
            _ => return false,
        };
        if let Some(dialog) = &mut self.dialog {
            dialog.permission_focus = PERMISSION_BITS[next];
        }
        true
    }

    pub fn permission_presentation(&self) -> PermissionPresentation {
        let view = self.file_permissions();
        let details = view.and_then(PermissionView::details);
        let draft = view.and_then(|view| view.draft_mode);
        let facts = match details {
            Some(details) => [
                fact("permissions.label.current", &access(details.mode)),
                fact("permissions.label.special", &special(details.mode)),
            ],
            None => {
                // Not read yet is not the same as unreadable, and neither is
                // shown as nothing.
                let state = ui::text(
                    if view.is_some_and(|view| view.phase == PermissionPhase::Inspecting) {
                        "permissions.value.reading"
                    } else {
                        "permissions.value.unreadable"
                    },
                );
                ["permissions.label.current", "permissions.label.special"]
                    .map(|label| fact(label, state))
            }
        };
        let changed = match (details, draft) {
            (Some(details), Some(draft)) => details.mode & 0o777 != draft,
            _ => false,
        };
        let draft = match (details, draft) {
            (Some(details), Some(draft)) if draft & !0o777 == 0 => {
                if changed {
                    ui::format(
                        "permissions.draft",
                        &[("access", &access((details.mode & 0o7000) | draft))],
                    )
                } else {
                    ui::text("permissions.draft.same").to_owned()
                }
            }
            _ => String::new(),
        };
        let note = match view {
            None => "permissions.note.refresh",
            Some(view) => match view.phase {
                PermissionPhase::Inspecting => "permissions.note.reading",
                PermissionPhase::Applying => "permissions.note.applying",
                PermissionPhase::Failed if self.file_permissions_editable() => {
                    "permissions.note.retry"
                }
                PermissionPhase::Failed => "permissions.note.refresh",
                PermissionPhase::Ready if view.applied => "permissions.note.applied",
                PermissionPhase::Ready if !details.is_some_and(|details| details.editable) => {
                    "permissions.note.read_only"
                }
                PermissionPhase::Ready if !self.worker_available => {
                    "This window can no longer reach its workers. Close and reopen File Explorer."
                }
                PermissionPhase::Ready if !self.file_permissions_editable() => {
                    "permissions.note.busy"
                }
                PermissionPhase::Ready if changed => "permissions.note.unapplied",
                PermissionPhase::Ready => "permissions.note.editable",
            },
        };
        PermissionPresentation {
            facts,
            draft,
            note: Some(ui::text(note).to_owned()),
            complaint: view.and_then(|view| view.error.clone()),
        }
    }

    /// The dialog's pressable controls as the pointer finds them, a disabled
    /// one counted as not there, so one that becomes usable counts as one
    /// that arrived.
    fn permission_controls(&self) -> Option<(u64, Vec<(Target, Rect)>)> {
        let dialog = self
            .dialog
            .as_ref()
            .filter(|dialog| dialog.kind == DialogKind::Properties)?;
        let placed = layout::dialog_of(self)?;
        let controls = placed
            .frame
            .buttons
            .iter()
            .enumerate()
            .map(|(index, area)| (Target::DialogButton(index), *area))
            .chain(placed.permissions.iter().flat_map(|grid| {
                grid.cells
                    .iter()
                    .map(|(area, bit)| (Target::PermissionBit(*bit), *area))
            }))
            .map(|(target, area)| {
                (
                    target,
                    if self.permission_control_enabled(target) {
                        area
                    } else {
                        Rect::EMPTY
                    },
                )
            })
            .collect();
        Some((dialog.identity, controls))
    }

    /// Run one worker answer, guarding every control of the open dialog it
    /// moved or made usable: those take no pointer input for a moment, as an
    /// exceptional notice's moved controls do in a name dialog.
    pub(super) fn guarding_permission_controls(
        &mut self,
        event: impl FnOnce(&mut Self) -> bool,
    ) -> bool {
        let answers = |app: &Self| -> Vec<String> {
            app.dialog
                .as_ref()
                .filter(|dialog| dialog.kind == DialogKind::Properties)
                .map(|dialog| dialog.buttons().into_iter().map(str::to_owned).collect())
                .unwrap_or_default()
        };
        let before = self.permission_controls();
        let named = answers(self);
        let changed = event(self);
        let Some((owner, mut before)) = before else {
            return changed;
        };
        // An answer that now does something else is a new one, wherever it stands.
        let renamed = answers(self);
        for (target, area) in &mut before {
            if let Target::DialogButton(index) = target {
                if named.get(*index) != renamed.get(*index) {
                    *area = Rect::EMPTY;
                }
            }
        }
        let Some((after_owner, after)) = self.permission_controls() else {
            return changed;
        };
        if owner != after_owner || before == after {
            return changed;
        }
        self.observe_dialog_controls(owner, before, after);
        true
    }
}

#[cfg(test)]
#[path = "permissions_dialog_tests.rs"]
mod tests;
