//! Permissions dialog UI: derives display state from PermissionView on layout/draw with no cached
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
    /// Owner, group, current access and special bits, in that order.
    pub facts: [String; 4],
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

fn access(mode: u32) -> String {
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

    pub fn permissions_available(&self) -> bool {
        let one = match self.context_menu.map(|menu| menu.about) {
            Some(MenuAbout::Entry(index)) => self.row(index).is_some(),
            _ => {
                self.selection_count() == 1
                    || (self.uses_listing_model() && self.listing_selection_pending())
            }
        };
        one && self.worker_available
            && self.pending_work.is_none()
            && self.dialog.is_none()
            && !self.in_trash()
            && !self.projected_root()
    }

    pub(super) fn begin_permissions(&mut self) {
        if self.defer_listing_action(super::listing_ui::DeferredAction::Permissions) {
            return;
        }
        if self.dialog.is_some() {
            return;
        }
        let paths = self.selected_paths();
        let [path] = paths.as_slice() else {
            self.say_quiet_key("permissions.choose_one");
            return;
        };
        let path = path.clone();
        if !self.permissions_available() || !self.inspect_file_permissions(path.clone()) {
            self.say_quiet_key(if self.worker_available {
                "One thing at a time — this is still working."
            } else {
                "This window can no longer reach its workers. Close and reopen File Explorer."
            });
            return;
        }
        let mut dialog = Dialog::new(
            DialogKind::FilePermissions,
            ui::key("Permissions"),
            ui::Presented::with_detail(ui::key("permissions.message"), path.display().to_string()),
        )
        .cancelling(ui::key("Close"))
        .with_alternative(ui::key("Refresh"))
        .confirming(ui::key("Apply"));
        dialog.permission_focus = FIRST_PERMISSION;
        self.dialog = Some(dialog);
        self.name_controls = None;
    }

    pub(super) fn permissions_dialog_open(&self) -> bool {
        self.dialog
            .as_ref()
            .is_some_and(|dialog| dialog.kind == DialogKind::FilePermissions)
    }

    fn permissions_applying(&self) -> bool {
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
                !self.permissions_applying()
                    && self.worker_available
                    && self.pending_work.is_none()
                    && self
                        .file_permissions()
                        .is_some_and(|view| !self.remote.projected(&view.path))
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
            .filter(|dialog| dialog.kind == DialogKind::FilePermissions)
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

    pub(super) fn refresh_permissions(&mut self) {
        let Some(index) = self.dialog.as_ref().and_then(Dialog::alternative_index) else {
            return;
        };
        if !self.permission_control_enabled(Target::DialogButton(index)) {
            return;
        }
        if let Some(path) = self.file_permissions().map(|view| view.path.clone()) {
            self.inspect_file_permissions(path);
        }
    }

    /// Close, from its button or from Escape. While a change is being applied
    /// the dialog stays, so its result has somewhere to be shown.
    pub(super) fn close_permissions_dialog(&mut self) {
        if self.close_file_permissions() {
            self.dialog = None;
            self.name_controls = None;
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
            Key::F5 => {
                self.take_alternative();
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
                fact(
                    "permissions.label.owner",
                    &ui::format(
                        "permissions.value.user",
                        &[("id", &details.owner.to_string())],
                    ),
                ),
                fact(
                    "permissions.label.group",
                    &ui::format(
                        "permissions.value.group",
                        &[("id", &details.group.to_string())],
                    ),
                ),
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
                [
                    "permissions.label.owner",
                    "permissions.label.group",
                    "permissions.label.current",
                    "permissions.label.special",
                ]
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
            .filter(|dialog| dialog.kind == DialogKind::FilePermissions)?;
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
        let before = self.permission_controls();
        let changed = event(self);
        let Some((owner, before)) = before else {
            return changed;
        };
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
