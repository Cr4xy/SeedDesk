//! Installations page for saved SeedDesk builds via `/usr/lib/seeddesk/seeddesk-saved-build` on an
//! off-thread worker (`controller`), working inside SeedDesk or standalone without a broker
//! connection. Destructive or session-restarting loads require inline confirmation bound to the
//! exact displayed list serial.

pub mod backend;
pub mod controller;
pub mod footage;
pub mod locale;
pub mod model;

use std::collections::HashMap;
use std::time::Duration;

use seeddesk_app_ui::search::Query;
use seeddesk_control_ui::{Action, Model, Row, View};

use self::controller::Controller;
use self::model::{
    Acceptance, Failure, Operation, SavedBuildEntry, Snapshot, StatusMessage,
    MAX_DISPLAYED_SAVED_BUILDS,
};

pub struct Installations {
    controller: Controller,
    started: bool,
    shown: Option<Snapshot>,
    serial: u64,
    search: String,
    confirming: Option<String>,
}

impl Default for Installations {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Installations {
    fn drop(&mut self) {
        self.controller.close();
    }
}

impl Installations {
    #[must_use]
    pub fn new() -> Self {
        Self::with_controller(Controller::new())
    }

    pub(crate) fn with_controller(controller: Controller) -> Self {
        Self {
            controller,
            started: false,
            shown: None,
            serial: 0,
            search: String::new(),
            confirming: None,
        }
    }

    fn observe(&mut self) {
        let snapshot = &self.controller.view().snapshot;
        if *snapshot != self.shown {
            self.shown = snapshot.clone();
            self.serial = self.serial.wrapping_add(1);
            // Any snapshot update invalidates an open inline confirmation so a
            // changed list can never confirm a stale saved build state.
            self.confirming = None;
        }
    }

    fn find_loadable_saved_build(
        &self,
        saved_build_id: &str,
        serial: &str,
    ) -> Option<&SavedBuildEntry> {
        if serial.parse::<u64>().ok() != Some(self.serial) || !self.controller.is_idle() {
            return None;
        }
        let snapshot = self.shown.as_ref()?;
        if snapshot.root_state_unverified {
            return None;
        }
        snapshot.saved_builds.iter().find(|saved_build| {
            saved_build.saved_build_id == saved_build_id
                && !saved_build.is_active
                && saved_build.root_state_available
        })
    }

    fn ask_confirm(&mut self, saved_build_id: &str, serial: &str) {
        if self
            .find_loadable_saved_build(saved_build_id, serial)
            .is_some()
        {
            self.confirming = Some(saved_build_id.to_owned());
        }
    }

    fn confirm_load(&mut self, saved_build_id: &str, serial: &str) {
        if serial.parse::<u64>().ok() != Some(self.serial) {
            return;
        }
        if self.confirming.as_deref() != Some(saved_build_id) {
            return;
        }
        let Some(saved_build) = self.find_loadable_saved_build(saved_build_id, serial) else {
            self.confirming = None;
            return;
        };
        let operation = Operation::Load {
            saved_build_id: saved_build.saved_build_id.clone(),
            requires_root_switch: saved_build.requires_root_switch,
        };
        self.confirming = None;
        self.controller.start(operation);
    }
}

fn failure_notice(failure: &Failure) -> String {
    match failure {
        Failure::HelperMissing => locale::text("error-helper-missing").to_owned(),
        Failure::InvalidOutput => locale::text("error-invalid-output").to_owned(),
        Failure::AuthorizationCancelled(None) => locale::text("error-auth-cancelled").to_owned(),
        Failure::AuthorizationCancelled(Some(detail)) => {
            format!("{}\n{detail}", locale::text("error-auth-cancelled"))
        }
        Failure::CommandFailed(detail) if detail.is_empty() => {
            locale::text("error-command-failed").to_owned()
        }
        Failure::CommandFailed(detail) => {
            format!("{}\n{detail}", locale::text("error-command-failed"))
        }
        Failure::TimedOut => locale::text("error-timed-out").to_owned(),
        Failure::Transport => locale::text("error-transport").to_owned(),
    }
}

fn failure_detail(failure: &Failure) -> Option<&str> {
    match failure {
        Failure::AuthorizationCancelled(Some(detail)) if !detail.is_empty() => Some(detail),
        Failure::CommandFailed(detail) if !detail.is_empty() => Some(detail),
        _ => None,
    }
}

fn saved_build_badges(saved_build: &SavedBuildEntry, root_unverified: bool) -> Vec<&'static str> {
    let mut badges = Vec::new();
    if saved_build.is_active {
        badges.push(locale::text("badge-active"));
    }
    if saved_build.is_pinned_loaded {
        badges.push(locale::text("badge-loaded"));
    }
    match saved_build.acceptance {
        Acceptance::Gated => badges.push(locale::text("badge-tested")),
        Acceptance::Ungated => badges.push(locale::text("badge-untested")),
        Acceptance::Dirty => badges.push(locale::text("badge-dirty")),
        Acceptance::Unknown => {}
    }
    if !root_unverified {
        if saved_build.requires_root_switch && saved_build.root_state_available {
            badges.push(locale::text("badge-root-password"));
        }
        if !saved_build.root_state_available {
            badges.push(locale::text("badge-root-unavailable"));
        }
    }
    badges
}

fn confirmation_text(saved_build: &SavedBuildEntry) -> &'static str {
    if saved_build.in_live_session {
        if saved_build.live_restart_supported {
            if saved_build.requires_root_switch {
                locale::text("confirm-live-restart-password")
            } else {
                locale::text("confirm-live-restart")
            }
        } else if saved_build.requires_root_switch {
            locale::text("confirm-live-next-login-password")
        } else {
            locale::text("confirm-live-next-login")
        }
    } else if saved_build.requires_root_switch {
        locale::text("confirm-outside-password")
    } else {
        locale::text("confirm-outside")
    }
}

fn saved_build_matches(query: &Query, saved_build: &SavedBuildEntry) -> bool {
    if query.is_empty() {
        return true;
    }
    query.matches_any([
        saved_build.first_ran_at.as_str(),
        saved_build.last_ran_at.as_str(),
        saved_build.commit_subject.as_str(),
        saved_build.build_id.as_str(),
        saved_build.saved_build_id.as_str(),
    ])
}

fn append_saved_build_rows(
    rows: &mut Vec<Row>,
    saved_build: &SavedBuildEntry,
    disambiguate_build: bool,
    root_unverified: bool,
    confirming: bool,
    idle: bool,
    serial: &str,
) {
    let id = &saved_build.saved_build_id;
    let first_ran = saved_build.display_first_ran_at();
    let badges = saved_build_badges(saved_build, root_unverified);
    let heading = if badges.is_empty() {
        locale::format("saved-build-heading", &[("first_ran_at", &first_ran)])
    } else {
        let joined = badges.join(" · ");
        locale::format(
            "saved-build-heading-badges",
            &[("first_ran_at", &first_ran), ("badges", &joined)],
        )
    };
    rows.push(Row::heading(&format!("saved_build:{id}:heading"), heading));

    let last_ran = saved_build.display_last_ran_at();
    let short_build = saved_build.short_build_id();
    let button_build = if disambiguate_build {
        let short_id: String = id.chars().take(8).collect();
        format!("{short_build} ({short_id})")
    } else {
        short_build.clone()
    };
    let subject = saved_build.display_subject();
    let details = if subject.is_empty() {
        locale::format(
            "saved-build-details",
            &[("last_ran_at", &last_ran), ("build", &short_build)],
        )
    } else {
        locale::format(
            "saved-build-details-subject",
            &[
                ("last_ran_at", &last_ran),
                ("build", &short_build),
                ("subject", &subject),
            ],
        )
    };
    rows.push(Row::text(&format!("saved_build:{id}:details"), details));

    if saved_build.is_pinned_loaded {
        rows.push(Row::text(
            &format!("saved_build:{id}:pinned"),
            locale::text("pinned-note"),
        ));
    }

    if !saved_build.is_active && saved_build.root_state_available && !root_unverified {
        if confirming {
            rows.push(Row::text(
                &format!("saved_build:{id}:confirm:note"),
                confirmation_text(saved_build),
            ));
            rows.push(
                Row::button(
                    format!("saved_build:{id}:confirm:go"),
                    locale::format("confirm-button", &[("build", &button_build)]),
                    idle,
                )
                .with_action(format!("confirm:{id}:{serial}")),
            );
            rows.push(
                Row::button(
                    format!("saved_build:{id}:confirm:cancel"),
                    locale::text("cancel-button"),
                    idle,
                )
                .with_action("cancel"),
            );
        } else {
            rows.push(
                Row::button(
                    format!("saved_build:{id}:load"),
                    locale::format("load-button", &[("build", &button_build)]),
                    idle,
                )
                .with_action(format!("ask:{id}:{serial}")),
            );
        }
    }
}

impl Model for Installations {
    fn view(&self) -> View {
        let state = self.controller.view();
        let idle = self.controller.is_idle();
        let serial = self.serial.to_string();
        let mut rows = vec![
            Row::text("about", locale::text("about")),
            Row::button("refresh", locale::text("refresh"), idle),
            Row::field("search", locale::text("search"), &self.search),
        ];

        if let Some(snapshot) = &self.shown {
            if snapshot.root_state_unverified {
                rows.push(Row::text("root:state", locale::text("root-unverified")));
            } else if snapshot.root_state_pending {
                rows.push(Row::text("root:state", locale::text("root-pending")));
            }
        }

        rows.push(Row::group_heading("saved_builds", locale::text("heading")));

        match &self.shown {
            None if state.running == Some(Operation::List) => {
                rows.push(Row::text("saved_builds:empty", locale::text("reading")));
            }
            None => {}
            Some(snapshot) if snapshot.saved_builds.is_empty() => {
                rows.push(Row::text("saved_builds:empty", locale::text("empty")));
            }
            Some(snapshot) => {
                let query = Query::new(&self.search);
                let visible: Vec<&SavedBuildEntry> = snapshot
                    .saved_builds
                    .iter()
                    .filter(|saved_build| saved_build_matches(&query, saved_build))
                    .take(MAX_DISPLAYED_SAVED_BUILDS)
                    .collect();
                let mut build_counts: HashMap<String, usize> = HashMap::new();
                for saved_build in &visible {
                    *build_counts
                        .entry(saved_build.short_build_id())
                        .or_insert(0) += 1;
                }
                for saved_build in &visible {
                    let disambiguate = build_counts
                        .get(&saved_build.short_build_id())
                        .copied()
                        .unwrap_or(0)
                        > 1;
                    let confirming =
                        self.confirming.as_deref() == Some(saved_build.saved_build_id.as_str());
                    append_saved_build_rows(
                        &mut rows,
                        saved_build,
                        disambiguate,
                        snapshot.root_state_unverified,
                        confirming,
                        idle,
                        &serial,
                    );
                }
                if visible.is_empty() {
                    rows.push(Row::text("saved_builds:empty", locale::text("no-matches")));
                }
            }
        }

        // Place status/error rows below controls so toggling them never shifts buttons above.
        match &state.running {
            Some(Operation::Load {
                requires_root_switch,
                ..
            }) => {
                rows.push(Row::text(
                    "progress:what",
                    if *requires_root_switch {
                        locale::text("loading-password")
                    } else {
                        locale::text("loading")
                    },
                ));
            }
            Some(Operation::List) if self.shown.is_some() => {
                rows.push(Row::text("progress:what", locale::text("reading")));
            }
            _ => {
                if let Some(status) = &state.last_status {
                    let line = match status {
                        StatusMessage::Prepared => locale::text("loaded-ok").to_owned(),
                        StatusMessage::SwitchCompleted => {
                            locale::text("loaded-switched").to_owned()
                        }
                        StatusMessage::HelperOutput(text) => text.clone(),
                    };
                    rows.push(Row::text("status:last", line));
                }
                if let Some(detail) = state.failure.as_ref().and_then(failure_detail) {
                    rows.push(Row::text("error:detail", detail));
                }
            }
        }

        View {
            title: locale::text("title").into(),
            rows,
            notice: state.failure.as_ref().map(failure_notice),
        }
    }

    fn action(&mut self, action: Action) {
        self.controller.poll();
        self.observe();
        match action {
            Action::Edit { id, value } if id == "search" => {
                if self.search != value {
                    self.search = value;
                    self.confirming = None;
                }
            }
            Action::Activate { id, .. } if id == "refresh" => {
                self.confirming = None;
                self.controller.start(Operation::List);
            }
            Action::Activate { id, .. } if id == "cancel" => {
                self.confirming = None;
            }
            Action::Activate { id, .. } => {
                let mut parts = id.split(':');
                match (parts.next(), parts.next(), parts.next(), parts.next()) {
                    (Some("ask"), Some(saved_build_id), Some(serial), None) => {
                        self.ask_confirm(saved_build_id, serial);
                    }
                    (Some("confirm"), Some(saved_build_id), Some(serial), None) => {
                        self.confirm_load(saved_build_id, serial);
                    }
                    _ => {}
                }
            }
            Action::Edit { .. } => {}
        }
        self.controller.poll();
        self.observe();
    }

    fn refresh(&mut self) {
        if !self.started {
            self.started = true;
            self.controller.start(Operation::List);
        }
        self.controller.poll();
        self.observe();
    }

    fn refresh_within(&self) -> Option<Duration> {
        self.controller.wait()
    }
}

#[cfg(test)]
mod tests;
