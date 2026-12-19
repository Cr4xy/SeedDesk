//! Settings → General rows: layout, drawing, hit testing, keyboard ring, a11y, scroll-into-view,
//! refresh, and save-with-rollback all walk GENERAL_ROWS so one entry wires up everywhere.
//! See docs/agents/reference/MUTATOR_WORKSPACES.md ("Settings → General rows").

use super::{Mutator, SettingsPanel};
use crate::ui::view::panels_localization::{format as panel_format, text as panel_text};
use crate::{ClickTarget, MutatorSettingsFile, MutatorSettingsStore};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum SettingId {
    BuildPreviewsOnDemand,
    RootCodeStopsAutomaticMerges,
    PushLandedWorkToOrigin,
    LiveChatHostLimit,
    TerminalChatsStartMutatorChats,
    MaintainerMode,
}

/// Maintainer work that keeps Maintainer Mode on while it lasts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MaintainerWork {
    FlakeHunt,
}

impl MaintainerWork {
    fn reason(self) -> &'static str {
        match self {
            Self::FlakeHunt => "settings.maintainer.flake_hunt",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum StepDirection {
    Lower,
    Raise,
}

pub(crate) struct Field<T> {
    pub(crate) shown: fn(&SettingsPanel) -> T,
    pub(crate) show: fn(&mut SettingsPanel, T),
    pub(crate) saved: fn(&MutatorSettingsFile) -> T,
    pub(crate) save: fn(&MutatorSettingsStore, T) -> anyhow::Result<()>,
    /// What else follows once the value has changed, by this window's own
    /// save or by another window's that this one reads.
    pub(crate) changed: Option<fn(&mut Mutator, T)>,
}

/// A number moved by − and + through the values `step` gives, each control
/// dimmed at its end of `lowest..=highest`. `lower` and `raise` name the
/// controls to a screen reader, given the value as `{value}`.
pub(crate) struct Stepper {
    pub(crate) field: Field<usize>,
    pub(crate) step: fn(usize, bool) -> usize,
    pub(crate) lowest: usize,
    pub(crate) highest: usize,
    pub(crate) lower: &'static str,
    pub(crate) raise: &'static str,
}

pub(crate) enum RowKind {
    Switch(Field<bool>),
    Stepper(Stepper),
}

pub(crate) struct GeneralRow {
    pub(crate) id: SettingId,
    pub(crate) label: &'static str,
    pub(crate) caption: &'static str,
    /// A second caption line some states add. A row that has one keeps the
    /// taller band whether or not the line shows, so nothing under it moves
    /// when it comes and goes.
    pub(crate) note: Option<fn(&SettingsPanel) -> Option<&'static str>>,
    /// Why the row cannot be changed now, when it cannot: it is drawn dimmed
    /// with this text in place of its caption and ignores presses.
    pub(crate) unavailable: Option<fn(&SettingsPanel) -> Option<&'static str>>,
    pub(crate) kind: RowKind,
}

pub(crate) const GENERAL_ROW_COUNT: usize = 6;

/// The rows in the order they stand under the CPU target.
pub(crate) static GENERAL_ROWS: [GeneralRow; GENERAL_ROW_COUNT] = [
    GeneralRow {
        id: SettingId::BuildPreviewsOnDemand,
        label: "p0025",
        caption: "p0026",
        note: None,
        unavailable: None,
        kind: RowKind::Switch(Field {
            shown: |panel| panel.build_previews_on_demand,
            show: |panel, on| panel.build_previews_on_demand = on,
            saved: |file| file.build_previews_on_demand,
            save: MutatorSettingsStore::set_build_previews_on_demand,
            changed: None,
        }),
    },
    GeneralRow {
        id: SettingId::RootCodeStopsAutomaticMerges,
        label: "p0974",
        caption: "p0975",
        note: None,
        unavailable: None,
        kind: RowKind::Switch(Field {
            shown: |panel| panel.root_code_stops_automatic_merges,
            show: |panel, on| panel.root_code_stops_automatic_merges = on,
            saved: |file| file.root_code_stops_automatic_merges,
            save: MutatorSettingsStore::set_root_code_stops_automatic_merges,
            changed: None,
        }),
    },
    GeneralRow {
        id: SettingId::PushLandedWorkToOrigin,
        label: "settings.push_landed.label",
        caption: "settings.push_landed.caption",
        // SeedDesk's own work is never pushed to the official repository,
        // which the switch says beside itself when origin is that.
        note: Some(|panel| {
            panel
                .seeddesk_origin_is_official
                .then_some("settings.push_landed.official")
        }),
        unavailable: None,
        kind: RowKind::Switch(Field {
            shown: |panel| panel.push_landed_work_to_origin,
            show: |panel, on| panel.push_landed_work_to_origin = on,
            saved: |file| file.push_landed_work_to_origin,
            save: MutatorSettingsStore::set_push_landed_work_to_origin,
            changed: None,
        }),
    },
    GeneralRow {
        id: SettingId::LiveChatHostLimit,
        label: "settings.live_chat_limit.label",
        caption: "settings.live_chat_limit.caption",
        note: None,
        unavailable: None,
        kind: RowKind::Stepper(Stepper {
            field: Field {
                shown: |panel| panel.live_chat_host_limit,
                show: |panel, limit| panel.live_chat_host_limit = limit,
                saved: |file| file.live_chat_host_limit,
                save: MutatorSettingsStore::set_live_chat_host_limit,
                changed: None,
            },
            step: crate::stepped_live_chat_host_limit,
            lowest: 1,
            highest: crate::MAX_LIVE_CHAT_HOST_LIMIT,
            lower: "settings.live_chat_limit.lower",
            raise: "settings.live_chat_limit.raise",
        }),
    },
    GeneralRow {
        id: SettingId::TerminalChatsStartMutatorChats,
        label: "p1611",
        caption: "p1612",
        note: None,
        unavailable: None,
        kind: RowKind::Switch(Field {
            shown: |panel| panel.terminal_chats_start_mutator_chats,
            show: |panel, on| panel.terminal_chats_start_mutator_chats = on,
            saved: |file| file.terminal_chats_start_mutator_chats,
            save: MutatorSettingsStore::set_terminal_chats_start_mutator_chats,
            // Chats terminals asked to start while it was off may start now.
            changed: Some(|window, on| window.readiness.models |= on),
        }),
    },
    GeneralRow {
        id: SettingId::MaintainerMode,
        label: "settings.maintainer.label",
        caption: "settings.maintainer.caption",
        note: None,
        // It can always be turned on.
        unavailable: Some(|panel| {
            panel
                .maintainer_work
                .filter(|_| panel.maintainer_mode)
                .map(MaintainerWork::reason)
        }),
        kind: RowKind::Switch(Field {
            shown: |panel| panel.maintainer_mode,
            show: |panel, on| panel.maintainer_mode = on,
            saved: |file| file.maintainer_mode,
            save: MutatorSettingsStore::set_maintainer_mode,
            changed: Some(Mutator::maintainer_mode_changed),
        }),
    },
];

impl GeneralRow {
    /// The height of the row's band in unscaled pixels: its label line and
    /// caption, and a second caption line for a row that can show one.
    pub(crate) fn band(&self) -> i32 {
        if self.note.is_some() {
            70
        } else {
            52
        }
    }

    pub(crate) fn note_text(&self, panel: &SettingsPanel) -> Option<&'static str> {
        self.note.and_then(|note| note(panel))
    }

    pub(crate) fn unavailable_reason(&self, panel: &SettingsPanel) -> Option<&'static str> {
        self.unavailable.and_then(|reason| reason(panel))
    }

    /// The controls the row offers, in keyboard order.
    pub(crate) fn targets(&self) -> Vec<ClickTarget> {
        match self.kind {
            RowKind::Switch(_) => vec![ClickTarget::SettingsSwitch(self.id)],
            RowKind::Stepper(_) => vec![
                ClickTarget::SettingsStep(self.id, StepDirection::Lower),
                ClickTarget::SettingsStep(self.id, StepDirection::Raise),
            ],
        }
    }
}

pub(crate) fn general_row(id: SettingId) -> &'static GeneralRow {
    GENERAL_ROWS
        .iter()
        .find(|row| row.id == id)
        .expect("every setting has a General row")
}

pub(crate) fn general_targets() -> impl Iterator<Item = ClickTarget> {
    GENERAL_ROWS.iter().flat_map(GeneralRow::targets)
}

pub(crate) fn stepper_moves(stepper: &Stepper, value: usize, direction: StepDirection) -> bool {
    match direction {
        StepDirection::Lower => value > stepper.lowest,
        StepDirection::Raise => value < stepper.highest,
    }
}

/// What a screen reader announces for one of the rows' controls, and its
/// role, or `None` for any other target.
pub(crate) fn general_control_text(
    target: ClickTarget,
    panel: &SettingsPanel,
) -> Option<(String, &'static str)> {
    let (id, direction) = match target {
        ClickTarget::SettingsSwitch(id) => (id, None),
        ClickTarget::SettingsStep(id, direction) => (id, Some(direction)),
        _ => return None,
    };
    let row = general_row(id);
    let (text, role) = match (&row.kind, direction) {
        (RowKind::Switch(field), None) => (
            panel_format(
                if (field.shown)(panel) {
                    "settings.switch.on"
                } else {
                    "settings.switch.off"
                },
                &[("label", panel_text(row.label))],
            ),
            "checkbox",
        ),
        (RowKind::Stepper(stepper), Some(direction)) => (
            panel_format(
                match direction {
                    StepDirection::Lower => stepper.lower,
                    StepDirection::Raise => stepper.raise,
                },
                &[("value", &(stepper.field.shown)(panel).to_string())],
            ),
            "button",
        ),
        _ => return None,
    };
    Some(match row.unavailable_reason(panel) {
        Some(reason) => (
            panel_format(
                "settings.row.unavailable",
                &[("label", &text), ("reason", panel_text(reason))],
            ),
            role,
        ),
        None => (text, role),
    })
}

pub(crate) fn load_general_settings(panel: &mut SettingsPanel, file: &MutatorSettingsFile) {
    for row in &GENERAL_ROWS {
        match &row.kind {
            RowKind::Switch(field) => (field.show)(panel, (field.saved)(file)),
            RowKind::Stepper(stepper) => (stepper.field.show)(panel, (stepper.field.saved)(file)),
        }
    }
}

impl Mutator {
    /// Take every row's value from the settings file, which another window or
    /// an earlier save of this one left there, running each row's change hook
    /// where its value moved.
    pub(super) fn adopt_general_settings(&mut self, file: &MutatorSettingsFile) {
        for row in &GENERAL_ROWS {
            match &row.kind {
                RowKind::Switch(field) => self.adopt_general_field(field, file),
                RowKind::Stepper(stepper) => self.adopt_general_field(&stepper.field, file),
            }
        }
    }

    fn adopt_general_field<T: Copy + PartialEq>(
        &mut self,
        field: &Field<T>,
        file: &MutatorSettingsFile,
    ) {
        let value = (field.saved)(file);
        if value == (field.shown)(&self.settings) {
            return;
        }
        (field.show)(&mut self.settings, value);
        if let Some(changed) = field.changed {
            changed(self, value);
        }
    }

    pub(super) fn maintainer_mode_poll_needed(&self) -> bool {
        let hunting = self.flake_hunt_automation.control.is_some()
            || self
                .flake_hunt_view
                .as_ref()
                .is_some_and(|view| view.status.is_running());
        let work = hunting.then_some(MaintainerWork::FlakeHunt);
        self.settings.maintainer_work != work
            || self
                .question_panels
                .iter()
                .any(|panel| panel.opens_wishlist != self.settings.maintainer_mode)
    }

    /// Keep what maintainer work is under way current, and what each question
    /// card may open.
    pub(super) fn poll_maintainer_mode(&mut self) {
        let hunting = self.flake_hunt_automation.control.is_some()
            || self
                .flake_hunt_view
                .as_ref()
                .is_some_and(|view| view.status.is_running());
        let work = hunting.then_some(MaintainerWork::FlakeHunt);
        if self.settings.maintainer_work != work {
            self.settings.maintainer_work = work;
            self.frames.invalidate();
        }
        for panel in &mut self.question_panels {
            panel.opens_wishlist = self.settings.maintainer_mode;
        }
    }

    /// The sidebar gains or loses the maintainer's buttons. With the mode off
    /// the pages they open close too, keeping what was written on them.
    fn maintainer_mode_changed(&mut self, on: bool) {
        if !on {
            self.close_wishlist();
            self.close_flake_hunt();
            self.close_release_gate();
            self.close_review_pr_dialog();
        }
        self.poll_maintainer_mode();
        self.publish_maintainer_mode();
        self.refresh_usage_view_from_cache();
        self.clamp_sidebar_scroll();
        self.frames.invalidate();
    }

    /// Publishes Maintainer Mode to Settings and desktop update warnings so they check SeedDesk's
    /// sources only while on.
    /// A failure only loses this change; the next window open or background update scan republishes
    /// it.
    pub(crate) fn publish_maintainer_mode(&self) {
        let Some(home) = self.settings.maintainer_mode_home.as_deref() else {
            return;
        };
        if let Err(error) = crate::publish_maintainer_mode(home, self.settings.maintainer_mode) {
            let _ = crate::diagnostic_line(format!(
                "mutator_maintainer_mode_unpublished error={error:#}\n"
            ));
        }
    }

    pub(super) fn toggle_general_switch(&mut self, id: SettingId) {
        self.poll_maintainer_mode();
        let row = general_row(id);
        let RowKind::Switch(field) = &row.kind else {
            return;
        };
        if row.unavailable_reason(&self.settings).is_some() {
            return;
        }
        let on = !(field.shown)(&self.settings);
        self.save_general_setting(field, on);
    }

    /// Move a stepped number one step and save it. The next press starts
    /// from the value this one shows, even before it is saved.
    pub(super) fn step_general_setting(&mut self, id: SettingId, direction: StepDirection) {
        let row = general_row(id);
        let RowKind::Stepper(stepper) = &row.kind else {
            return;
        };
        if row.unavailable_reason(&self.settings).is_some() {
            return;
        }
        let value = (stepper.step)(
            (stepper.field.shown)(&self.settings),
            direction == StepDirection::Raise,
        );
        self.save_general_setting(&stepper.field, value);
    }

    /// Show `value` at once and publish it on the filesystem worker; a
    /// failed save puts back the value it replaced and says why. One save
    /// runs at a time, so a press while another is pending does nothing.
    fn save_general_setting<T: Copy + PartialEq + Send + 'static>(
        &mut self,
        field: &'static Field<T>,
        value: T,
    ) {
        if self.workers.filesystem.pending("settings") {
            return;
        }
        let restore = (field.shown)(&self.settings);
        if value == restore {
            return;
        }
        (field.show)(&mut self.settings, value);
        self.settings.error = None;
        self.frames.invalidate();
        let store = self.settings_store.clone();
        let queued = self.filesystem(
            "settings".to_owned(),
            crate::frontend::filesystem::ProgressLabel::navigation("progress.Saving settings…"),
            move || (field.save)(&store, value),
            move |window, result| {
                match result {
                    Err(error) => {
                        (field.show)(&mut window.settings, restore);
                        window.settings.error = Some(crate::ui::view::panels_localization::notice(
                            "field.error.013",
                            &[],
                            Some(format!("{:#}", error)),
                        ));
                    }
                    Ok(()) => {
                        if let Some(changed) = field.changed {
                            changed(window, value);
                        }
                    }
                }
                window.frames.invalidate();
            },
        );
        if queued.is_err() {
            (field.show)(&mut self.settings, restore);
        }
        self.disk_error(queued);
    }
}
