//! Which machine a window shows, and adding another one.
//!
//! The picker at the end of the tab strip lists **This computer**, every
//! machine the person added, **Add machine…**, and **Remove** for each of
//! those machines, which connects to none of them. Choosing a machine starts
//! every page again from that machine's readings: its graphs, its process
//! table, and whatever was selected on the last one. Choosing the machine
//! already shown connects to it again where its connection ended. A remote
//! machine is only watched: nothing in this window can end, pause or
//! reschedule one of its processes.
//!
//! **Add machine…** asks for one SSH alias, or `user@host`, and offers the
//! names this computer already knows (see [`crate::machines::suggestions`]).
//! Adding saves the list and shows the new machine at once; whether it can be
//! reached is what the window then says while it connects.

use seeddesk_app_ui::combobox;
use seeddesk_app_widgets::field::SearchField;

use super::{App, Key, Tab};
use crate::locale;
use crate::remote::{self, valid_alias};
use crate::worker::{MachinesAnswer, RemoteView};

#[derive(Clone, Debug)]
pub struct AddMachine {
    pub field: SearchField,
    /// Names this computer already knows, offered as one press each.
    pub suggestions: Vec<String>,
    pub complaint: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddPart {
    Field,
    Suggestion(usize),
    Add,
    Cancel,
}

/// What stands beside the machine picker for another machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Marker {
    /// Graphs start when the window does; whether the machine could keep
    /// history is not known yet.
    LiveOnly,
    /// Graphs start when the window does, and a press installs the history
    /// service.
    KeepHistory,
    /// The history service there is older than this window's, and is being
    /// replaced now.
    Updating,
    /// The history service there is older than this window's, and replacing
    /// it without asking did not work: a press installs it again.
    Outdated,
    /// The history service is installed there and not running: a press
    /// installs and starts it again.
    Stopped,
    /// The machine cannot be reached until something is changed: a press
    /// connects to it again.
    Retry,
}

impl Marker {
    #[must_use]
    pub fn label(self) -> &'static str {
        crate::locale::text(match self {
            Self::LiveOnly => "Live only",
            Self::KeepHistory => "Live only · Keep history…",
            Self::Updating => "Updating history service…",
            Self::Outdated => "Update history service…",
            Self::Stopped => "History service stopped · Restart…",
            Self::Retry => "Try again",
        })
    }

    #[must_use]
    pub fn pressable(self) -> bool {
        self == Self::Retry || self.installs().is_some()
    }

    /// What a press does with the history service, as a command's name.
    #[must_use]
    pub fn installs(self) -> Option<&'static str> {
        Some(crate::locale::text(match self {
            Self::KeepHistory => "Install history service…",
            Self::Outdated => "Update history service…",
            Self::Stopped => "Restart history service…",
            Self::LiveOnly | Self::Updating | Self::Retry => return None,
        }))
    }

    #[must_use]
    pub fn trouble(self) -> bool {
        self == Self::Stopped
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MachineOption {
    ThisComputer,
    Remote(String),
    Add,
    Remove(String),
}

/// A saved remote machine waiting for the machine list to finish loading so
/// a machine removed from the list is skipped instead of connected to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PendingStartupMachine {
    alias: String,
    /// Switching to another machine ordinarily moves off Frame stalls to
    /// Performance; keep Frame stalls when the saved state asked for both.
    keep_stalls_tab: bool,
}

impl App {
    #[must_use]
    pub fn remote_machine(&self) -> Option<&str> {
        self.machine.as_deref()
    }

    /// The machine this window shows, or the saved one it is to show as soon
    /// as the machine list says it is still on it.
    #[must_use]
    pub fn chosen_machine(&self) -> Option<&str> {
        self.pending_startup_machine
            .as_ref()
            .map(|pending| pending.alias.as_str())
            .or(self.remote_machine())
    }

    pub(super) fn machines_answered(&mut self, answer: MachinesAnswer) {
        if let Some(list) = answer.list {
            self.machines_request.load = false;
            self.machines = list;
            if let Some(pending) = self.pending_startup_machine.take() {
                if self.machines.contains(&pending.alias) {
                    let keep_stalls = pending.keep_stalls_tab && self.tab == Tab::Stalls;
                    self.show_machine(Some(pending.alias));
                    if keep_stalls {
                        self.tab = Tab::Stalls;
                    }
                }
            }
        }
        if let Some((list, outcome)) = answer.saved {
            if self.machines_request.save.as_ref() == Some(&list) {
                self.machines_request.save = None;
            }
            if let Err(reason) = outcome {
                self.warn(reason);
            }
        }
        if let Some(suggestions) = answer.suggestions {
            self.machines_request.suggest = false;
            if let Some(adding) = &mut self.adding {
                adding.suggestions = suggestions
                    .into_iter()
                    .filter(|name| !self.machines.contains(name))
                    .collect();
            }
        }
    }

    #[must_use]
    pub fn machine_options(&self) -> Vec<MachineOption> {
        let mut options = vec![MachineOption::ThisComputer];
        options.extend(self.machines.iter().cloned().map(MachineOption::Remote));
        if self.machines.len() < crate::machines::MAX_MACHINES {
            options.push(MachineOption::Add);
        }
        options.extend(self.machines.iter().cloned().map(MachineOption::Remove));
        options
    }

    #[must_use]
    pub fn machine_option_label(option: &MachineOption) -> String {
        match option {
            MachineOption::ThisComputer => locale::text("This computer").to_owned(),
            MachineOption::Remote(alias) => alias.clone(),
            MachineOption::Add => locale::text("Add machine…").to_owned(),
            MachineOption::Remove(alias) => {
                locale::msg1("Remove {name} from this list", "name", alias)
            }
        }
    }

    #[must_use]
    pub fn machine_chooser_text(&self) -> String {
        self.machine
            .clone()
            .unwrap_or_else(|| crate::locale::text("This computer").to_owned())
    }

    #[must_use]
    pub fn selected_machine_option(&self) -> usize {
        let shown = self
            .machine
            .clone()
            .map_or(MachineOption::ThisComputer, MachineOption::Remote);
        self.machine_options()
            .iter()
            .position(|option| *option == shown)
            .unwrap_or(0)
    }

    pub(super) fn choose_machine_option(&mut self, index: usize) {
        let Some(option) = self.machine_options().into_iter().nth(index) else {
            return;
        };
        match option {
            MachineOption::ThisComputer => self.show_machine(None),
            MachineOption::Remote(alias) if self.machine.as_ref() == Some(&alias) => {
                self.retry_machine();
            }
            MachineOption::Remote(alias) => self.show_machine(Some(alias)),
            MachineOption::Add => self.open_add_machine(),
            MachineOption::Remove(alias) => {
                let list = self
                    .machines
                    .iter()
                    .filter(|machine| **machine != alias)
                    .cloned()
                    .collect::<Vec<_>>();
                self.keep_machines(list);
                if self.machine.as_ref() == Some(&alias) {
                    self.show_machine(None);
                }
            }
        }
    }

    pub fn show_machine(&mut self, machine: Option<String>) {
        self.pending_startup_machine = None;
        if self.machine == machine {
            return;
        }
        self.machine = machine;
        self.remote = None;
        self.retry_request = false;
        self.selected = None;
        self.question = None;
        self.menu = None;
        self.column_menu = None;
        self.reading = crate::system::Reading::default();
        self.measurement_taken = None;
        self.missing = 0;
        self.quiet = false;
        self.fault = None;
        self.sampling_fault = None;
        self.sampling_message = None;
        // The disk the person chose is one of this computer's.
        self.disk_choice = if self.machine.is_none() {
            self.kept.disk.clone()
        } else {
            crate::app::DiskChoice::MostBusy
        };
        self.disk_chooser.close();
        self.machine_chooser.close();
        // What was held still or pinned was the other machine's.
        if let Some(frozen) = self.frozen.take() {
            super::retire_samples(frozen.samples);
        }
        self.pinned = None;
        self.apply_history(crate::record::HistoryChange {
            base: 0,
            revision: 0,
            reset: true,
            appended: Vec::new(),
            evicted: Vec::new(),
        });
        // Frame stalls are this computer's own; another machine has none
        // this window can show.
        if self.machine.is_some() && self.tab == Tab::Stalls {
            self.tab = Tab::Performance;
        }
        self.rebuild();
        self.invalidate_sample();
    }

    fn keep_machines(&mut self, list: Vec<String>) {
        self.machines = list.clone();
        self.machines_request.save = Some(list);
        self.refresh();
    }

    pub(super) fn open_add_machine(&mut self) {
        self.pending_startup_machine = None;
        let mut field = SearchField::new();
        field.set_focused(true);
        self.adding = Some(AddMachine {
            field,
            suggestions: Vec::new(),
            complaint: None,
        });
        self.machine_chooser.close();
        self.machines_request.suggest = true;
        self.refresh();
    }

    pub fn cancel_add_machine(&mut self) {
        self.adding = None;
    }

    pub fn confirm_add_machine(&mut self) {
        let Some(adding) = &mut self.adding else {
            return;
        };
        let alias = adding.field.field().text().trim().to_owned();
        if !valid_alias(&alias) {
            adding.complaint = Some(
                crate::locale::text(
                    "Type the machine's SSH name, as you would after ssh in a terminal.",
                )
                .to_owned(),
            );
            return;
        }
        self.adding = None;
        if !self.machines.contains(&alias) {
            let mut list = self.machines.clone();
            list.push(alias.clone());
            self.keep_machines(list);
        }
        self.show_machine(Some(alias));
    }

    pub fn take_suggestion(&mut self, index: usize) {
        if let Some(adding) = &mut self.adding {
            if let Some(name) = adding.suggestions.get(index).cloned() {
                adding.field.field_mut().set(name);
                adding.field.set_focused(true);
                adding.complaint = None;
            }
        }
    }

    /// What stands beside the picker for a remote machine, or None while it runs this window's
    /// recorder version.
    #[must_use]
    pub fn remote_marker(&self) -> Option<Marker> {
        if self.failure().is_some_and(|failure| failure.permanent) {
            return Some(Marker::Retry);
        }
        self.history_marker()
    }

    /// How the machine shown keeps its history.
    #[must_use]
    pub fn history_marker(&self) -> Option<Marker> {
        self.machine.as_ref()?;
        let view = self.shown_view();
        let Some(service) = view.and_then(|view| view.service.as_ref()) else {
            return Some(Marker::LiveOnly);
        };
        if view.is_some_and(|view| view.updating) {
            return Some(Marker::Updating);
        }
        Some(match (&service.installed, service.running) {
            (None, _) => Marker::KeepHistory,
            (Some(_), Some(false)) => Marker::Stopped,
            _ if service.current() => return None,
            (Some(_), _) => Marker::Outdated,
        })
    }

    /// Press the marker that stood there when the press began. One that has
    /// changed since does nothing.
    pub(super) fn press_marker(&mut self, marker: Marker) {
        if self.remote_marker() != Some(marker) {
            return;
        }
        if marker == Marker::Retry {
            self.retry_machine();
        } else {
            self.install_history_service();
        }
    }

    /// Open SeedTerm with the history service's installer typed in for the
    /// machine shown.
    pub(super) fn install_history_service(&mut self) {
        if self
            .history_marker()
            .is_some_and(|marker| marker.installs().is_some())
        {
            self.install_request = self.machine.clone();
            self.refresh();
        }
    }

    /// Why the connection to the machine shown ended, while it is down.
    #[must_use]
    pub fn failure(&self) -> Option<remote::Failure> {
        match self.remote_status()? {
            (_, remote::Status::Ended(failure)) => Some(*failure),
            _ => None,
        }
    }

    /// Connect to the machine shown again now, where its connection ended.
    pub(super) fn retry_machine(&mut self) {
        if self.failure().is_some() {
            self.retry_request = true;
            self.refresh();
        }
    }

    pub(super) fn installer_answered(&mut self, outcome: Result<(), String>) {
        match outcome {
            Ok(()) => self.say_owned(
                locale::owned_text(
                    "SeedTerm has the installer typed in. Read it, then press Enter to install the history service.",
                ),
                false,
            ),
            Err(reason) => self.warn(reason),
        }
    }

    fn shown_view(&self) -> Option<&RemoteView> {
        let alias = self.machine.as_deref()?;
        self.remote.as_ref().filter(|view| view.alias == alias)
    }

    fn remote_status(&self) -> Option<(&str, &remote::Status)> {
        let alias = self.machine.as_deref()?;
        Some(match self.shown_view() {
            Some(view) => (alias, &view.status),
            None => (alias, &remote::Status::Connecting),
        })
    }

    /// What the window says while it is still reaching the machine shown.
    /// Not a failure, so it is said in the ordinary ink.
    #[must_use]
    pub fn remote_connecting(&self) -> Option<String> {
        match self.remote_status()? {
            (alias, remote::Status::Connecting) => Some(crate::locale::message(
                "Connecting to {name}…",
                &[("name", alias)],
            )),
            _ => None,
        }
    }

    #[must_use]
    pub fn remote_notice(&self) -> Option<String> {
        let failure = self.failure()?;
        Some(if failure.permanent {
            failure.words().to_owned()
        } else {
            format!(
                "{} {}",
                failure.words(),
                crate::locale::text("Task Manager tries again within a minute.")
            )
        })
    }

    pub(super) fn adding_field_mut(&mut self) -> Option<&mut seeddesk_app_widgets::field::Field> {
        self.adding.as_mut().map(|adding| adding.field.field_mut())
    }

    pub(super) fn press_adding(&mut self, part: AddPart) {
        match part {
            AddPart::Field => {}
            AddPart::Suggestion(index) => self.take_suggestion(index),
            AddPart::Add => self.confirm_add_machine(),
            AddPart::Cancel => self.cancel_add_machine(),
        }
    }

    pub(super) fn adding_key(&mut self, key: Key) -> bool {
        match key {
            Key::Enter => {
                self.confirm_add_machine();
                true
            }
            Key::Escape => {
                self.cancel_add_machine();
                true
            }
            _ => false,
        }
    }

    /// Restore startup tab and machine; a remote choice waits for the machine list via
    /// `Self::machines_answered` (skipping removed ones) and drops if the user picks or adds a
    /// machine first.
    pub(crate) fn restore_startup(
        &mut self,
        tab: Option<Tab>,
        machine: Option<crate::startup_state::SavedMachine>,
    ) -> bool {
        let mut changed = false;
        match machine {
            Some(crate::startup_state::SavedMachine::ThisComputer) => {
                self.pending_startup_machine = None;
                if self.machine.is_some() {
                    self.show_machine(None);
                    changed = true;
                }
            }
            Some(crate::startup_state::SavedMachine::Remote(alias)) => {
                if self.machines_request.load {
                    self.pending_startup_machine = Some(PendingStartupMachine {
                        alias,
                        keep_stalls_tab: tab == Some(Tab::Stalls),
                    });
                    if self.sample_active.is_none() && !self.sample_requested {
                        self.refresh();
                        changed = true;
                    }
                } else {
                    self.pending_startup_machine = None;
                    if self.machines.contains(&alias) && self.machine.as_deref() != Some(&alias) {
                        self.show_machine(Some(alias));
                        changed = true;
                    }
                }
            }
            None => {}
        }
        if let Some(tab) = tab {
            if self.tab != tab {
                self.show_tab(tab);
                self.disk_chooser.close();
                self.machine_chooser.close();
                changed = true;
            }
        }
        changed
    }

    pub(super) fn machine_list_key(&mut self, key: Key, typed: Option<&str>) -> bool {
        let Some(key) = seeddesk_app_widgets::combobox::key(key, typed) else {
            return false;
        };
        let count = self.machine_options().len();
        let visible = crate::layout::machine_list_rows(self);
        match self.machine_chooser.key(key, count, visible) {
            combobox::Response::Chosen(option) => self.choose_machine_option(option),
            combobox::Response::Moved | combobox::Response::Closed => {}
            combobox::Response::Unhandled => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Control, RowId};
    use crate::geom::Rect;
    use crate::remote;

    thread_local! {
        static KEPT: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn kept() -> Vec<String> {
        KEPT.with(|kept| kept.borrow().clone())
    }

    fn keep(list: &[String]) -> Result<(), String> {
        KEPT.with(|kept| *kept.borrow_mut() = list.to_vec());
        Ok(())
    }

    fn known(_: &[String]) -> Vec<String> {
        vec!["gpu-box".to_owned()]
    }

    fn window() -> App {
        let mut app = crate::test_support::unmeasured_app();
        app.test_worker = Some(crate::test_support::unmeasured_reader().with_stand_ins(
            crate::worker::Outside {
                load: kept,
                save: keep,
                suggest: known,
                ..crate::worker::Outside::stand_ins()
            },
        ));
        app.resized(1000, 760);
        app.refresh_now();
        app
    }

    fn option(app: &App, wanted: &MachineOption) -> usize {
        app.machine_options()
            .iter()
            .position(|option| option == wanted)
            .expect("the picker offers it")
    }

    #[test]
    fn a_machine_is_added_kept_and_shown_and_only_watched() {
        let mut app = window();
        assert_eq!(
            app.machine_options(),
            [MachineOption::ThisComputer, MachineOption::Add]
        );
        assert_eq!(app.machine_chooser_text(), "This computer");
        assert_eq!(app.remote_marker(), None);

        app.choose_machine_option(option(&app, &MachineOption::Add));
        assert!(app.adding.is_some());
        app.refresh_now();
        assert_eq!(app.adding.as_ref().unwrap().suggestions, ["gpu-box"]);

        app.adding_field_mut().unwrap().set("two words");
        assert!(app.adding_key(Key::Enter));
        assert!(app.adding.as_ref().unwrap().complaint.is_some());
        assert!(app.machines.is_empty());

        app.take_suggestion(0);
        assert_eq!(app.adding.as_ref().unwrap().field.field().text(), "gpu-box");
        app.adding_field_mut().unwrap().set(" builder ");
        app.confirm_add_machine();
        assert!(app.adding.is_none());
        assert_eq!(app.machines, ["builder"]);
        assert_eq!(app.remote_machine(), Some("builder"));
        let request = app.take_sample().expect("a reading of the new machine");
        assert_eq!(request.machine.as_deref(), Some("builder"));
        assert_eq!(request.machines.save, Some(vec!["builder".to_owned()]));
        let result = app.test_worker.as_mut().unwrap().sample(request);
        app.sample_finished(result);
        assert_eq!(kept(), ["builder"]);
        assert_eq!(app.machines_request.save, None, "the save was confirmed");

        assert_eq!(app.machine_chooser_text(), "builder");
        assert_eq!(app.remote_marker(), Some(Marker::LiveOnly));
        assert_eq!(
            app.remote_connecting().as_deref(),
            Some("Connecting to builder…")
        );
        assert_eq!(app.remote_notice(), None, "connecting is no failure");

        // Nothing here acts on another machine's processes.
        app.reading.processes = vec![crate::system::ProcessReading {
            process: crate::system::Process {
                pid: 42,
                name: "worker".to_owned(),
                ..Default::default()
            },
            ..Default::default()
        }];
        app.rebuild();
        app.selected = Some(RowId::Process(42));
        assert!(!app.enabled(Control::EndTask));
        assert!(!app.enabled(Control::FindWindow));
        app.ask_to_end();
        assert!(app.question.is_none());
        app.open_menu(RowId::Process(42), (10, 10));
        let menu = app.menu.as_ref().expect("what its row says can be copied");
        assert!(menu.remote);
        assert!(menu.items().iter().all(|item| matches!(
            item,
            crate::app::MenuItem::CopyName
                | crate::app::MenuItem::CopyPid
                | crate::app::MenuItem::CopyCommand
        )));
        assert_eq!(app.take_cores_request(), None);
    }

    #[test]
    fn a_connection_that_ended_says_why_and_that_it_will_be_tried_again() {
        let mut app = window();
        app.show_machine(Some("nas".to_owned()));
        app.remote = Some(RemoteView {
            alias: "nas".to_owned(),
            status: remote::Status::Ended(remote::Failure::transient(
                "That machine did not answer.",
            )),
            service: None,
            updating: false,
        });
        assert_eq!(
            app.remote_notice().as_deref(),
            Some("That machine did not answer. Task Manager tries again within a minute.")
        );
        assert_eq!(
            app.measurement_notice(),
            app.remote_notice(),
            "an ended connection is said where a stopped measurement is"
        );
        assert_eq!(app.remote_connecting(), None);
        app.remote = Some(RemoteView {
            alias: "nas".to_owned(),
            status: remote::Status::Live,
            service: None,
            updating: false,
        });
        assert_eq!(app.remote_notice(), None);
    }

    fn refused() -> RemoteView {
        RemoteView {
            alias: "nas".to_owned(),
            status: remote::Status::Ended(remote::Failure::permanent(
                "SSH could not find a machine by that name.",
            )),
            service: None,
            updating: false,
        }
    }

    #[test]
    fn a_lasting_failure_promises_no_retry_and_offers_one() {
        let mut app = window();
        app.machines = vec!["nas".to_owned()];
        app.show_machine(Some("nas".to_owned()));
        app.refresh_now();
        assert!(!app.command_table().get(15).expect("the retry").enabled);
        app.remote = Some(refused());
        assert_eq!(
            app.remote_notice().as_deref(),
            Some("SSH could not find a machine by that name.")
        );
        assert_eq!(app.remote_marker(), Some(Marker::Retry));
        let mut retried = |press: &dyn Fn(&mut App)| {
            app.remote = Some(refused());
            press(&mut app);
            let request = app.take_sample().expect("asked at once");
            app.sample_active = None;
            app.refresh();
            assert!(!app.take_sample().expect("the next reading").retry, "once");
            app.sample_active = None;
            request.retry
        };
        assert!(retried(&|app| {
            let marker = crate::layout::frame(app).marker;
            crate::test_support::click_rect(app, marker);
        }));
        assert!(retried(&|app| assert!(app.run_table_command(15))));
        assert!(
            retried(&|app| {
                let shown = app.selected_machine_option();
                app.choose_machine_option(shown);
            }),
            "choosing the machine again, as its notices say"
        );
    }

    #[test]
    fn a_press_begun_on_one_marker_never_lands_on_the_one_that_replaced_it() {
        let mut app = window();
        app.show_machine(Some("nas".to_owned()));
        app.remote = Some(refused());
        let marker = crate::layout::frame(&app).marker;
        let (x, y) = (f64::from(marker.right() - 4), f64::from(marker.centre_y()));
        app.pointer_moved(x, y);
        app.press();
        app.remote = Some(RemoteView {
            status: remote::Status::Live,
            service: Some(remote::Service {
                installed: None,
                running: None,
            }),
            ..refused()
        });
        assert_eq!(app.remote_marker(), Some(Marker::KeepHistory));
        assert_eq!(
            app.control_at(x, y),
            Some(Control::Marker(Marker::KeepHistory))
        );
        app.release();
        assert_eq!(app.install_request, None);
        assert!(!app.retry_request);
    }

    #[test]
    fn a_machine_gone_quiet_is_named_beside_its_last_reading() {
        let mut app = window();
        app.show_machine(Some("nas".to_owned()));
        app.remote = Some(RemoteView {
            status: remote::Status::Live,
            ..refused()
        });
        app.measured();
        app.hold_wall_seconds(1_000);
        app.measurement_taken = Some(995);
        assert_eq!(app.measurement_notice(), None);
        app.measurement_taken = Some(994);
        let notice = app.measurement_notice().expect("it fell quiet");
        assert_eq!(
            notice,
            "nas has not sent a new reading. The figures shown are its last ones."
        );
        assert!(app.measuring(), "the last figures stay");
    }

    #[test]
    fn remote_actions_stay_in_reach_of_the_keys_in_a_narrow_window() {
        let mut app = window();
        assert!(
            app.command_table().get(15).is_none() && app.command_table().get(16).is_none(),
            "this computer needs neither"
        );
        app.machines = vec!["nas".to_owned()];
        app.show_machine(Some("nas".to_owned()));
        app.resized(560, 380);
        for (installed, running, name) in [
            (None, None, "Install history service…"),
            (Some("old"), Some(true), "Update history service…"),
            (Some("old"), Some(false), "Restart history service…"),
        ] {
            app.remote = Some(RemoteView {
                status: remote::Status::Live,
                service: Some(remote::Service {
                    installed: installed.map(str::to_owned),
                    running,
                }),
                ..refused()
            });
            assert!(
                crate::layout::frame(&app).marker.is_empty(),
                "no room for it"
            );
            let table = app.command_table();
            let command = table.get(16).expect("the history service");
            assert_eq!((command.name.as_str(), command.enabled), (name, true));
            assert!(app.run_table_command(16));
            assert_eq!(app.install_request.take().as_deref(), Some("nas"));
        }
        assert!(app.run_table_command(14), "the list of machines");
        assert!(app.machine_chooser.is_open());
        // This computer, nas, Add machine…, Remove nas.
        assert!(app.key(Key::End, Default::default(), None));
        assert!(app.key(Key::Enter, Default::default(), None));
        assert!(app.machines.is_empty());
        assert_eq!(app.remote_machine(), None);
    }

    #[test]
    fn a_saved_machine_is_removed_without_connecting_to_it() {
        let mut app = window();
        app.machines = vec!["builder".to_owned(), "nas".to_owned()];
        app.show_machine(Some("builder".to_owned()));
        let remove = option(&app, &MachineOption::Remove("nas".to_owned()));
        app.choose_machine_option(remove);
        assert_eq!(app.machines, ["builder"]);
        assert_eq!(app.remote_machine(), Some("builder"), "still shown");
        assert_eq!(app.machines_request.save, Some(vec!["builder".to_owned()]));
    }

    #[test]
    fn the_marker_follows_the_history_service_and_a_press_asks_for_the_installer_once() {
        let mut app = window();
        app.show_machine(Some("builder".to_owned()));
        assert_eq!(app.remote_marker(), Some(Marker::LiveOnly));
        let mut seen = |service: Option<remote::Service>, updating: bool| {
            app.remote = Some(RemoteView {
                alias: "builder".to_owned(),
                status: remote::Status::Live,
                service,
                updating,
            });
            app.remote_marker()
        };
        let service = |installed: Option<&str>, running: Option<bool>| {
            Some(remote::Service {
                installed: installed.map(str::to_owned),
                running,
            })
        };
        let carried = remote::RECORDER_VERSION;
        assert_eq!(seen(service(None, None), false), Some(Marker::KeepHistory));
        assert_eq!(seen(service(Some(carried), Some(true)), false), None);
        assert_eq!(
            seen(service(Some(carried), Some(false)), false),
            Some(Marker::Stopped)
        );
        assert_eq!(
            seen(service(Some("old"), Some(true)), true),
            Some(Marker::Updating)
        );
        assert_eq!(
            seen(service(Some("old"), Some(true)), false),
            Some(Marker::Outdated)
        );
        assert!(Marker::Stopped.trouble() && !Marker::KeepHistory.trouble());
        assert!(!Marker::LiveOnly.pressable() && !Marker::Updating.pressable());

        seen(service(None, None), false);
        let marker = crate::layout::frame(&app).marker;
        let (x, y) = crate::test_support::centre(marker);
        assert_eq!(
            app.control_at(x, y),
            Some(Control::Marker(Marker::KeepHistory))
        );
        crate::test_support::click_rect(&mut app, marker);
        let request = app.take_sample().expect("a reading carries the request");
        assert_eq!(request.install.as_deref(), Some("builder"));
        app.sample_active = None;
        app.refresh();
        assert_eq!(app.take_sample().expect("the next reading").install, None);

        app.installer_answered(Err("SeedTerm is not available.".to_owned()));
        assert!(app.status.text().contains("SeedTerm is not available."));
    }

    thread_local! {
        static MACHINE: std::cell::RefCell<Option<remote::Sending>> = const { std::cell::RefCell::new(None) };
        static UPDATE_ENDED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        static UPDATES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    fn report(version: &str) -> Vec<u8> {
        format!("V task-manager-recorder-{version}\nA active\n").into_bytes()
    }

    fn markers_through_an_update(after: &[u8]) -> Vec<Option<Marker>> {
        const OLD: &str = "0000000000000000";
        MACHINE.with(|machine| machine.borrow_mut().take());
        UPDATE_ENDED.with(|ended| ended.set(false));
        UPDATES.with(|updates| updates.set(0));
        let mut app = window();
        app.read_with(crate::test_support::unmeasured_reader().with_stand_ins(
            crate::worker::Outside {
                connect: |alias| {
                    let (feed, machine) = remote::Feed::fed(alias);
                    let mut text = report(OLD);
                    text.extend_from_slice(&remote::tests::two_moments());
                    machine.send(&text);
                    MACHINE.with(|slot| *slot.borrow_mut() = Some(machine));
                    feed
                },
                update: |_, _| {
                    UPDATES.with(|updates| updates.set(updates.get() + 1));
                    Some(crate::worker::Update::new(|| {
                        UPDATE_ENDED.with(std::cell::Cell::get)
                    }))
                },
                ..crate::worker::Outside::stand_ins()
            },
        ));
        let send = |text: &[u8]| {
            MACHINE.with(|machine| machine.borrow().as_ref().expect("connected").send(text));
        };
        let mut markers = Vec::new();
        app.show_machine(Some("builder".to_owned()));
        app.refresh_now();
        assert_eq!(UPDATES.with(std::cell::Cell::get), 1, "the update started");
        markers.push(app.remote_marker());
        app.refresh_now();
        markers.push(app.remote_marker());

        // The update ends. What the machine said before still names the old
        // recorder, and so does a report read in the same reading the end
        // is seen in: it may have been sent before the update ended.
        UPDATE_ENDED.with(|ended| ended.set(true));
        send(&report(OLD));
        app.refresh_now();
        markers.push(app.remote_marker());
        send(&remote::tests::two_moments());
        app.refresh_now();
        markers.push(app.remote_marker());

        send(after);
        app.refresh_now();
        markers.push(app.remote_marker());
        app.refresh_now();
        markers.push(app.remote_marker());
        assert_eq!(UPDATES.with(std::cell::Cell::get), 1, "tried once");
        markers
    }

    #[test]
    fn the_marker_says_updating_until_the_machine_reports_after_the_update() {
        let updating = Some(Marker::Updating);
        assert_eq!(
            markers_through_an_update(&report(remote::RECORDER_VERSION)),
            [updating, updating, updating, updating, None, None],
            "a machine that runs the recorder carried now shows no marker"
        );
        assert_eq!(
            markers_through_an_update(&report("0000000000000000")),
            [
                updating,
                updating,
                updating,
                updating,
                Some(Marker::Outdated),
                Some(Marker::Outdated)
            ],
            "an update that did not take is pressable again"
        );
        let stopped = b"V task-manager-recorder-0000000000000000\nA failed\n";
        assert_eq!(markers_through_an_update(stopped)[4], Some(Marker::Stopped));
    }

    #[test]
    fn removing_the_machine_shown_goes_back_to_this_computer() {
        let mut app = window();
        app.machines = vec!["builder".to_owned(), "nas".to_owned()];
        app.choose_machine_option(option(&app, &MachineOption::Remote("nas".to_owned())));
        assert_eq!(app.remote_machine(), Some("nas"));
        assert_eq!(app.selected_machine_option(), 2);
        app.tab = Tab::Stalls;
        app.show_machine(Some("builder".to_owned()));
        assert_eq!(
            app.tab,
            Tab::Performance,
            "frame stalls are this computer's"
        );
        let remove = option(&app, &MachineOption::Remove("builder".to_owned()));
        assert_eq!(
            App::machine_option_label(&MachineOption::Remove("builder".to_owned())),
            "Remove builder from this list"
        );
        app.choose_machine_option(remove);
        assert_eq!(app.machines, ["nas"]);
        assert_eq!(app.remote_machine(), None);
        assert_eq!(app.machines_request.save, Some(vec!["nas".to_owned()]));
    }

    #[test]
    fn the_picker_and_its_list_are_pressed_like_any_combobox() {
        let mut app = window();
        app.machines = vec!["builder".to_owned()];
        let chooser = crate::layout::frame(&app).machine_chooser;
        assert!(!chooser.is_empty());
        let (x, y) = crate::test_support::centre(chooser);
        assert_eq!(app.control_at(x, y), Some(Control::MachineChooser));
        crate::test_support::click_rect(&mut app, chooser);
        assert!(app.machine_chooser.is_open());
        let list = crate::layout::machine_list(&app);
        let row = Rect::from(list.option(1).expect("builder's row"));
        let (x, y) = crate::test_support::centre(row);
        assert_eq!(app.control_at(x, y), Some(Control::MachineOption(1)));
        assert_eq!(app.machine_chooser.highlighted(), 0, "the machine shown");
        assert!(app.pointer_moved(x, y), "the hovered option is drawn lit");
        assert_eq!(app.machine_chooser.highlighted(), 1);
        app.press();
        app.release();
        assert!(!app.machine_chooser.is_open());
        assert_eq!(app.remote_machine(), Some("builder"));
        let frame = crate::layout::frame(&app);
        assert!(!frame.marker.is_empty());
        assert!(frame.marker.right() <= frame.machine_chooser.x);
        let last_tab = (0..Tab::ALL.len())
            .filter_map(|index| frame.tabs.slot(index))
            .map(|slot| slot.visible.right())
            .max()
            .unwrap();
        assert!(last_tab <= frame.marker.x);
    }

    #[test]
    fn add_machine_is_answered_with_the_pointer_and_the_keys() {
        let mut app = window();
        app.open_add_machine();
        app.refresh_now();
        let dialog = crate::layout::add_machine(&app).expect("the question stands");
        assert_eq!(dialog.suggestions.len(), 1);
        let (x, y) = crate::test_support::centre(dialog.suggestions[0]);
        assert_eq!(
            app.control_at(x, y),
            Some(Control::Adding(AddPart::Suggestion(0)))
        );
        crate::test_support::click_rect(&mut app, dialog.suggestions[0]);
        assert_eq!(app.adding.as_ref().unwrap().field.field().text(), "gpu-box");
        // Nothing behind the question can be pressed.
        let (x, y) = crate::test_support::centre(crate::layout::frame(&app).machine_chooser);
        assert_eq!(app.control_at(x, y), None);
        crate::test_support::click_rect(&mut app, dialog.placed.buttons[0]);
        assert!(app.adding.is_none());
        assert_eq!(app.remote_machine(), Some("gpu-box"));

        app.open_add_machine();
        assert!(app.adding_key(Key::Escape));
        assert!(app.adding.is_none());
    }
}
