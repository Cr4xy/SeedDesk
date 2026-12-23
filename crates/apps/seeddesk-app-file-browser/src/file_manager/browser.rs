//! Ordinary Explorer business adapter over the real shared browser. No view.
use super::{Controller, Effect, Event, Selection, VERSION};
use crate::{
    app::{App, FileManagerNavigation},
    explorer_locale as ui,
    status_line::Words,
};
use std::path::PathBuf;

#[derive(Default, Debug)]
pub struct Update {
    pub changed: bool,
    pub acknowledge: Option<u64>,
    pub activation_token: Option<String>,
}

/// Carries another program's requests into the shared browser, whose own
/// Properties dialog shows what is asked about; this only keeps whose request
/// it answers. A window owns one host, and closes it with the window.
#[derive(Default)]
pub struct Host {
    intents: Controller,
    revision: Option<u64>,
    listing: Option<u64>,
    /// The request whose folder a worker is still looking at, and that
    /// folder: its listing is bound once the window goes there.
    arriving: Option<(u64, PathBuf)>,
    latest: u64,
    startup: String,
    properties_token: Option<String>,
    /// The request the open Properties dialog answers.
    properties: Option<u64>,
}

impl Host {
    pub fn event(&mut self, app: &mut App, event: Event) -> Update {
        let mut update = self.synchronize(app);
        match event {
            Event::Files { version, intent } if version == VERSION && intent.valid() => {
                update.acknowledge = Some(intent.correlation);
                if intent.correlation <= self.latest {
                    return update;
                }
                self.latest = intent.correlation;
                self.listing = None;
                self.arriving = None;
                self.startup = seeddesk_ui::file_manager::activation_token(&intent.startup_id)
                    .unwrap_or_default()
                    .into();
                let deferred = self.deferred(app);
                let effect = self.intents.receive(intent, deferred);
                self.effect(app, effect, &mut update);
                self.revision = Some(app.file_manager_revision());
            }
            Event::Cancelled {
                version,
                correlation,
            } if version == VERSION => {
                self.intents.cancel(correlation);
                if correlation == self.latest {
                    self.listing = None;
                    self.arriving = None;
                    update.changed = true;
                }
                if self.properties == Some(correlation) {
                    self.retire_properties();
                    app.withdraw_file_manager_properties(correlation);
                    update.changed = true;
                }
            }
            _ => {}
        }
        update
    }

    pub fn settle(&mut self, app: &mut App) -> Update {
        let mut update = self.synchronize(app);
        if self.deferred(app) {
            return update;
        }
        let effect = self.intents.resume(false);
        self.effect(app, effect, &mut update);
        if let Some((correlation, directory)) = self.arriving.clone() {
            match app.file_manager_navigation_arrived(&directory) {
                None => {}
                Some(Some(listing)) => {
                    self.arriving = None;
                    self.intents.bind_listing(correlation, listing);
                    self.listing = Some(listing);
                    self.revision = Some(app.file_manager_revision());
                    update.changed = true;
                }
                // The window said why it did not go there.
                Some(None) => {
                    self.arriving = None;
                    self.intents.cancel(correlation);
                    update.changed = true;
                }
            }
        }
        // A watch may have requested a newer read before the first answer
        // arrived. Follow only that accepted lane within the same navigation.
        if let (Some(bound), Some(current)) = (self.listing, app.listing_identity()) {
            if bound != current {
                self.intents.bind_listing(self.latest, current);
                self.listing = Some(current);
            }
        }
        if let Some(listing) = self.listing {
            if let Some(outcome) = app.file_manager_listing_outcome(listing) {
                if app.uses_listing_model() {
                    let Some(cleanup) = seeddesk_app_ui::clipboard::ContentRetirement::acquire()
                    else {
                        self.intents.cancel(self.latest);
                        self.listing = None;
                        app.notice.say(Words::trouble(crate::explorer_locale::text(
                            "listing.selection.unavailable",
                        )));
                        update.changed = true;
                        return update;
                    };
                    if let Some(targets) =
                        self.intents
                            .listed_targets(listing, &app.directory, outcome)
                    {
                        self.listing = None;
                        if let Some(reason) = targets.error {
                            app.clear_selection();
                            app.notice.say(Words::trouble(not_revealed(&reason)));
                        } else if targets.clear_automatic_selection {
                            app.reveal_listing_paths(targets.paths, cleanup.into_shared());
                        }
                        update.changed = true;
                    }
                    return update;
                }
                let paths = app.rows().map(|row| row.path.clone()).collect::<Vec<_>>();
                let rows = outcome.map(|_| paths.as_slice());
                if let Some(selection) = self.intents.listed(listing, &app.directory, rows) {
                    self.listing = None;
                    apply_selection(app, &paths, selection);
                    update.changed = true;
                }
            }
        }
        update
    }

    fn synchronize(&mut self, app: &App) -> Update {
        let update = Update::default();
        // The person closed the dialog, or something that mattered more took its place.
        if self.properties.is_some() && app.file_manager_properties() != self.properties {
            self.retire_properties();
        }
        if self
            .revision
            .is_some_and(|revision| revision != app.file_manager_revision())
        {
            self.intents.manual_change();
            self.listing = None;
            self.arriving = None;
            self.revision = None;
        }
        update
    }

    fn effect(&mut self, app: &mut App, effect: Effect, update: &mut Update) {
        match effect {
            Effect::Navigate {
                correlation,
                directory,
                show_hidden,
                startup_id,
            } => {
                match app.navigate_for_file_manager(&directory, show_hidden) {
                    Some(navigation) => {
                        match navigation {
                            FileManagerNavigation::Listing(listing) => {
                                self.intents.bind_listing(correlation, listing);
                                self.listing = Some(listing);
                            }
                            // The window comes forward now, not once the
                            // worker answers: the press's token lapses
                            // within seconds.
                            FileManagerNavigation::Inspecting => {
                                self.arriving = Some((correlation, directory));
                            }
                        }
                        self.revision = Some(app.file_manager_revision());
                        update.activation_token = (!startup_id.is_empty()).then_some(startup_id);
                        update.changed = true;
                    }
                    None => {
                        self.intents.cancel(correlation);
                        app.notice
                            .say(Words::trouble(ui::text("file_manager.folder.refused")));
                        update.changed = true;
                    }
                }
            }
            Effect::Properties(request) => {
                let lifetime = request.lifetime;
                if request.valid() && app.show_properties_for_file_manager(lifetime, request.paths)
                {
                    self.properties = Some(lifetime);
                    self.properties_token =
                        (!self.startup.is_empty()).then(|| self.startup.clone());
                } else {
                    app.notice
                        .say(Words::trouble(ui::text("file_manager.properties.refused")));
                }
                update.changed = true;
            }
            Effect::Deferred | Effect::Ignored => {}
        }
    }

    fn deferred(&self, app: &App) -> bool {
        app.file_manager_deferred() || self.properties.is_some()
    }

    /// Call only once the dialog was drawn. Taking the token redeems it once; duplicates, deferred requests and late view callbacks
    /// never acquire a token for a different request.
    pub fn properties_shown(&mut self, lifetime: u64) -> Option<String> {
        if self.properties? != lifetime {
            return None;
        }
        self.properties_token.take()
    }

    /// The request the open dialog answers; a later one waits until it is closed.
    pub fn properties_request(&self) -> Option<u64> {
        self.properties
    }

    fn retire_properties(&mut self) {
        self.properties = None;
        self.properties_token = None;
    }

    pub fn close(&mut self) {
        self.intents.manual_change();
        self.listing = None;
        self.revision = None;
        self.retire_properties();
    }
}

fn not_revealed(reason: &str) -> String {
    ui::detail("file_manager.items.refused", reason)
}

fn apply_selection(app: &mut App, paths: &[std::path::PathBuf], selection: Selection) {
    if selection.clear_automatic_selection {
        let selected = selection
            .rows
            .iter()
            .filter_map(|index| paths.get(*index).cloned())
            .collect::<Vec<_>>();
        app.select_file_manager_paths(&selected);
    }
    if let Some(reason) = selection.error {
        app.notice.say(Words::trouble(not_revealed(&reason)));
    } else if !selection.missing.is_empty() {
        app.notice.say(Words::trouble(ui::plural(
            "file_manager.items.missing",
            selection.missing.len(),
            &[("count", &crate::regional::integer(selection.missing.len()))],
        )));
    }
}

#[cfg(test)]
mod tests;
