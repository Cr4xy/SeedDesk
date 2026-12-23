//! Bridges Wayland/window events to [`App`]; the NetworkManager watcher thread pushes updates via a
//! channel on the window loop.
//! Uncontrolled enterprise-sheet fields request pastes via [`Effect::RequestPaste`], read on the
//! shared clipboard as a window-level paste distinct from any field paste.

use std::any::Any;
use std::time::{Duration, Instant};

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_storage::owned_work::{Completion, OwnedWorkLane, RunWorkers, WorkerReply};
use seeddesk_app_ui::clipboard::{Received, Want};
use seeddesk_app_ui::CursorShape;
use seeddesk_app_widgets::field_input::Input;
use seeddesk_app_widgets::keys;
use seeddesk_app_widgets::scroll_view::Wheel;
use seeddesk_app_widgets::split_pane::{self, Memory, SplitPane};
use seeddesk_ui::ButtonState;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Modifiers};
use smithay_client_toolkit::seat::pointer::{PointerEventKind, BTN_LEFT};

use super::app::{App, Effect, Key};
use super::client::Command;
use super::configuration_app::{Action as ConfigAction, CloseState, Configuration};
use super::enterprise_custody;
use super::host::{self, Host, Update};
use super::layout;
use crate::page::{Page, Preclose};
use crate::pages::Environment;

const ENTERPRISE_TICK: Duration = Duration::from_millis(100);
const NM_UNAVAILABLE: &str = "NetworkManager is unavailable. Retry when the service is running.";

fn fail_custody(operation: &enterprise_custody::Operation) {
    operation.settle(enterprise_custody::Outcome::Failed(
        seeddesk_locale::message_value::deferred(NM_UNAVAILABLE, &[]),
    ));
}

pub struct NetworkPage {
    app: App,
    updates: std::sync::mpsc::Receiver<Update>,
    host: Option<Host>,
    /// The finite workers of the application's run, which keep an admitted
    /// enterprise save after the window has gone.
    workers: RunWorkers,
    custody: OwnedWorkLane<()>,
    /// A paste was asked for and the shared clipboard has not been told yet.
    paste_wanted: bool,
    /// The shared clipboard is reading a paste for the page itself.
    paste_reading: bool,
    shown: bool,
    /// Whether the host was last told to follow the machine, which is how it
    /// starts.
    following: bool,
}

impl NetworkPage {
    pub fn new(text: Text, environment: &Environment) -> Self {
        let mut app = App::new(text);
        app.configuration =
            Configuration::with_runtime(environment.workers.clone(), environment.wake.clone());
        app.configuration.act(ConfigAction::ProxyLoad);
        let (updates, received) =
            seeddesk_app_storage::wake_channel::channel(environment.wake.clone());
        let host = match host::start(&updates, host::WATCHING_WINDOW) {
            Ok(host) => Some(host),
            Err(error) => {
                app.gone(&format!(
                    "The part of this page that follows the network could not start: {error}"
                ));
                None
            }
        };
        let mut custody = OwnedWorkLane::default();
        custody.wake_with(environment.wake.clone());
        Self {
            app,
            updates: received,
            host,
            workers: environment.workers.clone(),
            custody,
            paste_wanted: false,
            paste_reading: false,
            shown: true,
            following: true,
        }
    }

    /// Follow the machine while the page is shown. A hidden page goes on
    /// following it only until an admitted save or join has ended, which a
    /// description is what tells.
    fn follow(&mut self) {
        let follow = self.shown || self.close_state() == CloseState::Pending;
        if follow != self.following {
            self.following = follow;
            if let Some(host) = &self.host {
                host.watch(follow);
            }
        }
    }

    fn custody_finished(&mut self) {
        if let Some(received) = self.custody.work.try_receive() {
            let ran = matches!(received.reply, WorkerReply::Answer(()));
            if !ran {
                if let Some(operation) = &self.app.enterprise_operation {
                    fail_custody(operation);
                }
            }
            let completion = if ran {
                Completion::Succeeded
            } else {
                Completion::Failed
            };
            let _ = self.custody.work.accept(&received.token, completion);
        }
        self.app.enterprise_custody_poll();
    }

    pub(super) fn describes(&mut self, update: Update) {
        match update {
            Update::Described(machine, applied) => self.app.describe(*machine, applied),
            Update::Refused(reason) => self.app.refused(reason),
            Update::Gone(reason) => {
                self.app.configuration.profiles.service_lost();
                self.app.gone(&reason);
            }
            Update::JoinFinished { sequence, result } => {
                self.app.join_finished(sequence, result.map_err(Into::into))
            }
            Update::Configuration(event) => self.app.configuration_event(event),
            Update::Enterprise(event) => self.app.enterprise_event(event),
            Update::SimFinished { ticket, outcome } => self.app.sim_finished(ticket, outcome),
            Update::RadioFinished { sequence, outcome } => {
                self.app.radio_finished(sequence, outcome)
            }
            Update::SharingFinished { sequence, result } => {
                self.app.sharing_finished(sequence, result)
            }
            Update::CaptiveFinished { sequence, result } => self
                .app
                .captive_finished(sequence, result.map_err(Into::into)),
        }
    }

    fn settle(&mut self) {
        // A waiter that has finished leaves room for another.
        self.custody_finished();
        for order in std::mem::take(&mut self.app.outbox) {
            let profile_failure = match &order.command {
                Command::Profile(c) | Command::GuardedProfile { command: c, .. } => {
                    Some(c.failed(super::configuration::Failure::Unavailable))
                }
                _ => None,
            };
            let sequence = order.sequence;
            let join = matches!(order.command, Command::Join { .. } | Command::Rejoin { .. });
            let captive = order.command.captive_action().is_some();
            let domain = matches!(
                order.command,
                Command::Radios(_)
                    | Command::Sharing(_)
                    | Command::Sim(_)
                    | Command::Enterprise { .. }
                    | Command::LoadEnterprise { .. }
            )
            .then(|| order.clone());
            let custody = match &order.command {
                Command::Enterprise {
                    custody: Some(env), ..
                } => Some(std::sync::Arc::clone(&env.operation)),
                _ => None,
            };
            let sent = match (&self.host, &custody) {
                (Some(host), Some(_)) => enterprise_custody::admit(
                    &mut self.custody,
                    &self.workers,
                    host.orders(),
                    order,
                ),
                (Some(host), None) => host.ask(order),
                (None, _) => false,
            };
            if sent {
                continue;
            }
            if let Some(operation) = custody {
                fail_custody(&operation);
            }
            if let Some(order) = domain {
                self.describes(host::unavailable(order, &mut 0));
            } else if let Some(event) = profile_failure {
                self.app.configuration_event(event);
            } else if join {
                self.app.join_finished(sequence, Err(NM_UNAVAILABLE.into()));
            } else if captive {
                self.app
                    .captive_finished(sequence, Err(NM_UNAVAILABLE.into()));
            } else {
                self.app.refused(NM_UNAVAILABLE);
            }
        }
        for Effect::RequestPaste in std::mem::take(&mut self.app.effects) {
            self.paste_wanted = true;
        }
    }

    /// Handles completed and pending page-level paste requests; non-text clipboard content pastes
    /// nothing, matching text-field paste behavior.
    fn paste(&mut self, input: &mut Input) {
        if self.paste_reading {
            if let Some(pasted) = input.clipboard.take_pasted() {
                self.paste_reading = false;
                // A paste that brought nothing says why, rather than leaving
                // the field as it was without a word.
                match pasted.and_then(Received::into_text) {
                    Ok(text) => {
                        self.app.pasted(&text);
                        self.app.dirty = true;
                    }
                    Err(failure) => self.app.paste_failed(failure),
                }
            }
        }
        if self.paste_wanted {
            self.paste_wanted = false;
            self.paste_reading = input.clipboard.paste_for_window(Want::TEXT);
        }
    }

    /// Handles a key while the sidebar divider has focus; non-movement keys release divider focus
    /// and fall through to normal page key handling.
    fn divider_key(&mut self, keysym: u32, control: bool) -> bool {
        if !self.app.sidebar_split.has_keys() {
            return false;
        }
        // Whatever it moved or gave back, it looks different now.
        self.app.dirty = true;
        if !self.app.divider_reachable() {
            self.app.sidebar_split.give_keys_back();
            return false;
        }
        let layout = layout::compute(&self.app);
        let key = Key::from_keysym(keysym).unwrap_or(Key::Character);
        split_pane::key_in_window(
            &mut [(&mut self.app.sidebar_split, &layout.split)],
            key,
            control,
        )
    }

    /// Aggregates close state across the saved profiles sheet, passphrase sheet, and enterprise
    /// form; in-flight admitted work takes precedence over unsaved drafts.
    fn close_state(&self) -> CloseState {
        match (
            self.app.configuration.close_state(),
            self.app.legacy_close_state(),
        ) {
            (CloseState::Pending, _) | (_, CloseState::Pending) => CloseState::Pending,
            (CloseState::Unsaved, _) | (_, CloseState::Unsaved) => CloseState::Unsaved,
            (CloseState::Clean, CloseState::Clean) => CloseState::Clean,
        }
    }
}

impl Page for NetworkPage {
    fn preclose(&self) -> Preclose<'_> {
        match self.close_state() {
            CloseState::Clean => Preclose::Clean,
            CloseState::Unsaved => Preclose::Unsaved(self.app.configuration.close_name()),
            CloseState::Pending => Preclose::Saving(self.app.configuration.close_name()),
        }
    }
    fn leave_wait_message(&self) -> Option<seeddesk_app_services::regional::OwnedMessage> {
        Some(super::configuration_locale::owned(
            "Wait for the current network operation to finish. You can cancel leaving and keep editing.",
        ))
    }
    fn can_leave(&self) -> bool {
        self.close_state() == CloseState::Clean
    }
    fn leaving(&mut self) {
        self.app.configuration.leaving();
    }
    fn save_before_close(&mut self) {
        self.app.configuration_action(ConfigAction::SaveAll);
        self.app.save_legacy_drafts();
        self.settle();
    }
    fn discard_before_close(&mut self) {
        self.app.configuration_action(ConfigAction::DiscardAll);
        self.app.discard_legacy_drafts();
    }
    fn reveal_unsaved(&mut self, _: &mut Input) -> bool {
        // Saved-profiles sheet owns its drafts and edited profile; passphrase sheet and enterprise
        // form live on the page itself (legacy).
        if self.app.configuration.close_state() == CloseState::Unsaved {
            self.app.open_configuration();
        } else {
            self.app.reveal_legacy_draft();
        }
        self.app.dirty = true;
        true
    }
    fn commands(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        self.app.command_table()
    }
    fn command(&mut self, _: &mut Input, action: u32) -> bool {
        let changed = self.app.run_table_command(action);
        self.settle();
        changed
    }
    fn resized(&mut self, width: i32, height: i32) {
        self.app.resize(width, height);
    }
    fn set_scale(&mut self, scale: i32) {
        self.app.text.set_scale(scale);
        self.app.dirty = true;
    }
    fn appearance_changed(&mut self) {
        self.app.appearance_changed();
    }

    fn poll(&mut self, input: Option<&mut Input>, now: Instant) -> bool {
        while let Ok(update) = self.updates.try_recv() {
            self.describes(update);
        }
        self.app.dirty |= self.app.moved_controls.get_mut().expire(now);
        self.app.enterprise_tick_at(now);
        self.custody_finished();
        self.app.dirty |= self.app.sharing.expire(now);
        self.app.dirty |= self.app.configuration.poll();
        self.app.configuration_tick();
        self.app.flush_configuration();
        self.settle();
        self.follow();
        if let Some(input) = input {
            self.app.dirty |= input.poll(&mut self.app, now);
            self.paste(input);
        }
        self.app.dirty
    }

    fn wait(&self) -> Option<Duration> {
        if self.paste_reading || self.paste_wanted {
            return Some(Duration::from_millis(16));
        }
        self.app
            .enterprise
            .as_ref()
            .map(|_| ENTERPRISE_TICK)
            .into_iter()
            // File Explorer's answer for the saved profiles sheet is looked
            // for as often as the enterprise editor's.
            .chain(self.app.configuration_asking().then_some(ENTERPRISE_TICK))
            .chain(
                self.app
                    .moved_controls
                    .borrow()
                    .wait(seeddesk_ui::clock::behaviour()),
            )
            .chain(self.app.sharing.wait(Instant::now()))
            .min()
    }

    fn paint(&mut self, canvas: &mut Canvas) {
        self.app.configuration_sync();
        self.app.draw(canvas);
        self.app.dirty = false;
    }

    fn key(&mut self, input: &mut Input, event: &KeyEvent, modifiers: Modifiers) -> bool {
        let keysym = event.keysym.raw();
        if self.divider_key(keysym, modifiers.ctrl) {
            return true;
        }
        let modifiers = keys::modifiers(modifiers);
        if input.key(&mut self.app, keysym, event.utf8.as_deref(), modifiers) {
            self.app.dirty = true;
            return true;
        }
        let typed = keys::typed_text(keysym, event.utf8.as_deref(), modifiers);
        let key = Key::from_keysym(keysym).unwrap_or(Key::Character);
        if self.app.key(key, modifiers, typed.as_deref()) {
            self.settle();
        }
        self.app.dirty
    }

    fn keyboard_focus(&mut self, input: &mut Input, focused: bool) -> bool {
        input.focus(&mut self.app, focused);
        if !focused {
            self.paste_reading = false;
            self.paste_wanted = false;
            self.app.sidebar_split.give_keys_back();
        }
        self.app.dirty = true;
        true
    }

    fn pointer(
        &mut self,
        input: &mut Input,
        kind: &PointerEventKind,
        (x, y): (f64, f64),
        modifiers: Modifiers,
    ) -> bool {
        // The divider beside the sidebar reads the pointer first, so nothing
        // under its grip takes a press meant for it; never while the sheet or
        // the enterprise editor stands in front of it.
        if self.app.divider_reachable() {
            let layout = layout::compute(&self.app);
            let pointed = self
                .app
                .sidebar_split
                .pointer_at(&layout.split, (x, y), kind);
            self.app.dirty |= pointed.redraw;
            if pointed.taken {
                if matches!(kind, PointerEventKind::Press { .. }) {
                    // Nothing either side is under the pointer while it
                    // holds the divider.
                    self.app.pointer_left();
                }
                return self.app.dirty;
            }
        } else if self.app.sidebar_split.leave() {
            // Whatever stands in front of it, the pointer is not on it.
            self.app.dirty = true;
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
            self.app.dirty = true;
            return true;
        }
        match kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.app.pointer_moved(x, y)
            }
            PointerEventKind::Leave { .. } => self.app.pointer_left(),
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => self.app.pressed(x, y),
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                self.app.released(x, y)
            }
            PointerEventKind::Axis { vertical, .. } => self.app.wheel(Wheel::of(vertical)),
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => {}
        }
        self.settle();
        self.app.dirty
    }

    fn hovered_button_state(&mut self) -> Option<ButtonState> {
        self.app.pointer_state()
    }
    fn cursor(&mut self) -> CursorShape {
        self.app
            .sidebar_split
            .cursor()
            .filter(|_| self.app.divider_reachable())
            .unwrap_or_else(|| CursorShape::for_button(self.app.pointer_state()))
    }
    fn dividers(&mut self) -> Vec<&mut SplitPane> {
        self.app
            .divider_reachable()
            .then_some(&mut self.app.sidebar_split)
            .into_iter()
            .collect()
    }
    fn remember_dividers(&mut self, memory: &Memory) {
        self.app.sidebar_split = self.app.sidebar_split.clone().remembered_in(memory);
    }
    fn shown(&mut self, shown: bool) {
        if !shown {
            self.app.page_hidden();
        }
        self.shown = shown;
        self.follow();
    }
    fn reveal(&mut self, setting: &str) -> bool {
        let shown = self.app.reveal_setting(setting);
        self.settle();
        shown
    }
    fn inspect(&mut self, x: f64, y: f64) -> Option<serde_json::Value> {
        serde_json::to_value(super::inspect::payload(&self.app, x, y)?).ok()
    }
    fn inventory(&mut self, max_nodes: u32) -> Option<serde_json::Value> {
        serde_json::to_value(super::inspect::inventory(&self.app, max_nodes)).ok()
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(any(test, feature = "test-support"))]
impl NetworkPage {
    pub fn app_mut(&mut self) -> &mut App {
        &mut self.app
    }

    pub fn for_test(app: App) -> Self {
        Self {
            app,
            updates: std::sync::mpsc::channel().1,
            host: None,
            workers: Default::default(),
            custody: Default::default(),
            paste_wanted: false,
            paste_reading: false,
            shown: true,
            following: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Instant;

    use seeddesk_app_drawing::text::Text;
    use seeddesk_settings_ui::test_support::Frame;
    use seeddesk_ui::network_activity::Preferences;
    use serde_json::Value;

    use super::{host, layout, App, Command, Key, NetworkPage, Preclose, Update, Wheel};
    use crate::activation::Show;
    use crate::form::FormPage;
    use crate::page::{Page, Tab, TabbedEntry};
    use crate::pages::network::{
        app::Target,
        captive,
        client::Joined,
        enterprise_client::SavedEdit,
        enterprise_custody::{Operation, Outcome as CustodyOutcome},
        enterprise_ui::Control as EnterpriseControl,
        fixture,
        model::{Active, Device, Kind, Machine, Network, Reach, Security, State},
        radio, sharing, sheets, sim,
    };
    use crate::pages::network_activity;
    use crate::tabbed::Tabbed;

    const WIDTH: i32 = 1000;
    const HEIGHT: i32 = 680;
    const MODEM_DEV: &str = "/org/freedesktop/NetworkManager/Devices/9";

    fn described_app() -> App {
        let mut app = App::for_test();
        app.describe(fixture::described(), 0);
        app
    }

    fn modem_machine() -> Machine {
        Machine {
            manager_owner: ":1.44".into(),
            devices: vec![Device {
                path: MODEM_DEV.into(),
                kind: Kind::Modem,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    /// Builds the fixture-backed Network page with in-memory activity preferences; the returned
    /// receiver signals once the activity tab has read them.
    fn network_page() -> (Tabbed, mpsc::Receiver<()>) {
        let (woke, wakes) = mpsc::channel();
        let entry = TabbedEntry {
            title: "Network",
            tabs: &[
                Tab {
                    title: "Connections",
                    section: "network",
                    settings: &[],
                    synonyms: &[],
                },
                Tab {
                    title: "Network activity",
                    section: "network-activity",
                    settings: &[],
                    synonyms: &[],
                },
            ],
        };
        let activity = FormPage::new(
            Text::new().unwrap(),
            entry.tabs[1].title,
            Box::new(network_activity::Settings::with_io(
                // Every check on, which only a read of the saved choices
                // shows: until then the tab shows each check off.
                Box::new(|| Ok(Preferences::ENABLED)),
                Box::new(|change| {
                    let mut preferences = Preferences::ENABLED;
                    change.apply(&mut preferences);
                    Ok(preferences)
                }),
            )),
            Box::new(move || {
                let _ = woke.send(());
            }),
        );
        let mut page = Tabbed::new(
            Text::new().unwrap(),
            entry,
            vec![
                Box::new(NetworkPage::for_test(described_app())),
                Box::new(activity),
            ],
        );
        page.set_scale(1);
        page.resized(WIDTH, HEIGHT);
        (page, wakes)
    }

    fn paint(page: &mut Tabbed) {
        Frame::render(WIDTH, HEIGHT, 1, |canvas| page.paint(canvas))
            .keep(seeddesk_app_media::frame_png::keep);
    }

    /// The node of an inventory with this role whose label begins so.
    fn node<'a>(inventory: &'a Value, role: &str, label: &str) -> &'a Value {
        inventory["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["role"] == role && n["label"].as_str().unwrap_or("").starts_with(label))
            .unwrap_or_else(|| panic!("no {role} {label} in {inventory}"))
    }

    /// Where a node's first region is, in logical pixels: its top, and its
    /// middle.
    fn placed(node: &Value) -> (f64, (f64, f64)) {
        let rect = &node["region"]["spans"][0]["rectangle"];
        let at = |k: &str| rect[k].as_f64().unwrap() / 1024.0;
        (
            at("y"),
            (at("x") + at("width") / 2.0, at("y") + at("height") / 2.0),
        )
    }

    /// Collects node strings (labels, values, identities) from the inventory while skipping numbers
    /// and source locations: neither is exposed text, and region coordinates could match a secret's
    /// digits by chance.
    fn inventory_texts(app: &App) -> Vec<String> {
        fn collect(value: &Value, texts: &mut Vec<String>) {
            match value {
                Value::String(s) => texts.push(s.clone()),
                Value::Array(items) => items.iter().for_each(|v| collect(v, texts)),
                Value::Object(fields) => fields.values().for_each(|v| collect(v, texts)),
                _ => {}
            }
        }
        let inv = serde_json::to_value(super::super::inspect::inventory(app, u32::MAX)).unwrap();
        let mut texts = Vec::new();
        for node in inv["nodes"].as_array().unwrap() {
            for (field, value) in node.as_object().unwrap() {
                if field != "sources" {
                    collect(value, &mut texts);
                }
            }
        }
        texts
    }

    #[test]
    fn sim_controls_send_once_keep_a_refused_draft_and_clear_it_on_hide() {
        let sim::Outcome::Read(Ok(mut snapshot)) = sim::synthetic_samples().remove(0).1 else {
            panic!();
        };
        snapshot.target.network_owner = ":1.44".into();
        snapshot.target.device = MODEM_DEV.into();
        let mut app = App::for_test();
        app.describe(modem_machine(), 0);
        app.open_panel(sheets::Kind::Sim);
        let Command::Sim(read) = app.outbox.pop().unwrap().command else {
            panic!()
        };
        app.sim_finished(read.ticket, sim::Outcome::Read(Ok(snapshot)));
        app.sheets.sim.fields[0].set("0012");
        let exposed: Vec<_> = inventory_texts(&app)
            .into_iter()
            .filter(|t| t.contains("0012"))
            .collect();
        assert!(
            exposed.is_empty(),
            "the PIN is in the inventory: {exposed:?}"
        );
        app.panel_activate(sheets::Control::SimSubmit);
        app.panel_activate(sheets::Control::SimSubmit);
        assert_eq!(
            app.outbox.len(),
            1,
            "a pending form cannot send a second code"
        );
        let Command::Sim(sent) = app.outbox.pop().unwrap().command else {
            panic!()
        };
        let sim::Action::Submit {
            credentials: sim::Credentials::Pin(pin),
            ..
        } = &sent.action
        else {
            panic!();
        };
        assert_eq!(pin.as_str(), "0012");
        app.sim_finished(
            sent.ticket,
            sim::Outcome::NotSent {
                reason: sim::Failure::Denied,
                current: None,
            },
        );
        assert_eq!(app.sheets.sim.fields[0].text(), "0012");
        app.panel_activate(sheets::Control::SimSubmit);
        assert!(
            app.outbox.is_empty(),
            "another attempt requires a fresh deliberate read"
        );
        let mut page = NetworkPage::for_test(app);
        page.shown(false);
        assert!(page.app.sheets.open.is_none());
        assert!(page.app.sheets.sim.fields.iter().all(|f| f.is_empty()));
    }

    #[test]
    fn a_hidden_page_stops_asking_about_the_machine_until_it_is_shown_again() {
        let (orders, asked) = mpsc::channel();
        let mut page = NetworkPage::for_test(described_app());
        page.host = Some(host::Host::controlled(orders));
        let told = || -> Vec<Command> { asked.try_iter().map(|order| order.command).collect() };
        page.shown(true);
        assert!(told().is_empty(), "it was following already");
        page.shown(false);
        assert_eq!(told(), [Command::Watch(false)]);
        page.shown(false);
        page.poll(None, Instant::now());
        assert!(told().is_empty());
        page.shown(true);
        assert_eq!(told(), [Command::Watch(true)]);
    }

    #[test]
    fn a_hidden_page_follows_an_admitted_save_to_its_end() {
        let (orders, asked) = mpsc::channel();
        let mut page = NetworkPage::for_test(described_app());
        page.host = Some(host::Host::controlled(orders));
        let told = || -> Vec<Command> { asked.try_iter().map(|order| order.command).collect() };
        let operation = Operation::new(5, String::new(), b"Neighbour".to_vec());
        page.app.enterprise_operation = Some(operation.clone());
        page.shown(false);
        assert!(told().is_empty(), "only a description tells how it ended");
        operation.settle(CustodyOutcome::Connected);
        page.poll(None, Instant::now());
        assert_eq!(told(), [Command::Watch(false)]);
    }

    #[test]
    fn every_radio_row_can_be_reached_with_keys_and_the_wheel() {
        let mut app = App::for_test();
        app.open_panel(sheets::Kind::Radios);
        let sequence = app.radios.pending.as_ref().unwrap().0;
        let snapshot = radio::Snapshot {
            radios: (0..20)
                .map(|i| {
                    let path = format!("/org/bluez/hci{i}");
                    radio::Radio {
                        identity: radio::Identity {
                            owner: ":1.44".into(),
                            kind: radio::Kind::Bluetooth,
                            path: path.clone(),
                            devices: vec![(path, String::new())],
                        },
                        enabled: Some(true),
                        hardware_enabled: None,
                    }
                })
                .collect(),
            issues: Vec::new(),
        };
        app.radio_finished(sequence, radio::Outcome::Read(snapshot));
        let has = |app: &App, name: &str| {
            layout::compute(app)
                .panel
                .unwrap()
                .rows
                .iter()
                .any(|r| r.label_text.contains(name))
        };
        assert_eq!(
            layout::compute(&app).panel.unwrap().radio_extent.content,
            20
        );
        assert!(has(&app, "hci0"));
        assert!(!has(&app, "hci19"));
        assert!(app.key(Key::End, Default::default(), None));
        assert!(has(&app, "hci19"));
        app.wheel(Wheel::notches(-100));
        assert!(has(&app, "hci0"));
    }

    #[test]
    fn sim_read_settles_without_a_worker_and_target_loss_retires_its_ticket() {
        let mut app = App::for_test();
        app.describe(modem_machine(), 0);
        assert!(app.begin_sim_read().is_ok());
        let mut page = NetworkPage::for_test(app);
        page.settle();
        assert_eq!(
            page.app.sim.phase,
            sim::Phase::Finished(sim::Outcome::NotSent {
                reason: sim::Failure::MissingNetworkManager,
                current: None
            })
        );
        assert!(page.app.begin_sim_read().is_ok());
        let order = page.app.outbox.pop().unwrap();
        page.app.describe(Machine::default(), 0);
        let cancelled = page.app.sim.phase.clone();
        page.describes(host::unavailable(order, &mut 0));
        assert!(matches!(
            cancelled,
            sim::Phase::Cancelled {
                submission_was_pending: false
            }
        ));
        assert_eq!(page.app.sim.phase, cancelled);
    }

    #[test]
    fn radio_and_sharing_orders_settle_matching_conversations_without_a_worker() {
        let mut app = App::for_test();
        assert!(app.begin_radio(radio::Action::Read));
        assert!(!app.begin_radio(radio::Action::Read));
        let mut page = NetworkPage::for_test(app);
        page.settle();
        assert!(page.app.radios.pending.is_none());
        assert_eq!(
            page.app.radios.snapshot.as_ref().unwrap().state(),
            radio::State::Unknown
        );
        let target = sharing::Target {
            owner: ":1.44".into(),
            device: "/device".into(),
            interface: "wlan-test".into(),
            hardware_address: "AA:BB:CC:DD:EE:FF".into(),
            active: "/active".into(),
            access_point: "/ap".into(),
            ssid: b"Lab".to_vec(),
        };
        let action = page.app.sharing.prepare(92, target);
        page.app.outbox.push(host::Order {
            sequence: 92,
            command: Command::Sharing(Box::new(action)),
        });
        page.settle();
        assert!(page.app.sharing.pending.is_none());
        assert_eq!(
            page.app.sharing.failure,
            Some(sharing::Failure::Unavailable)
        );
    }

    #[test]
    fn a_provider_change_or_hidden_page_revokes_revealed_details_immediately() {
        for hide in [false, true] {
            let mut app = App::for_test();
            let machine = Machine {
                manager_owner: ":1.44".into(),
                devices: vec![Device {
                    path: "/device".into(),
                    interface: "wlan-test".into(),
                    hardware_address: "AA:BB:CC:DD:EE:FF".into(),
                    kind: Kind::Wireless,
                    state: State::Connected,
                    active: Some(Active {
                        path: "/active".into(),
                        ..Default::default()
                    }),
                    networks: vec![Network {
                        path: "/ap".into(),
                        raw_name: b"Lab".to_vec(),
                        active: true,
                        security: Security::Wpa2,
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            };
            app.describe(machine, 0);
            app.open_panel(sheets::Kind::Sharing);
            let (sequence, sharing::Action::Prepare { target, .. }) =
                app.sharing.pending.clone().unwrap()
            else {
                panic!();
            };
            let candidate = sharing::Candidate {
                target,
                device_udi: "device-udi".into(),
                access_point_address: "AA:00:00:00:00:01".into(),
                profile: "/profile".into(),
                uuid: "profile-uuid".into(),
                version: 1,
                ssid: "Lab".into(),
            };
            app.sharing
                .finish(sequence, Ok(sharing::Outcome::Ready(candidate.clone())));
            assert!(app.reveal_sharing());
            let sequence = app.sharing.pending.as_ref().unwrap().0;
            let now = Instant::now();
            let secret = sharing::Secret::new("synthetic-passphrase".into(), now).unwrap();
            app.sharing_finished(
                sequence,
                Ok(Box::new(sharing::Outcome::Revealed(sharing::Details {
                    candidate,
                    secret: secret.clone(),
                }))),
            );
            assert!(secret.is_live(now));
            assert_eq!(app.sharing.wait(now), Some(sharing::SECRET_LIFETIME));
            let inv =
                serde_json::to_string(&super::super::inspect::inventory(&app, u32::MAX)).unwrap();
            assert!(!inv.contains("synthetic-passphrase"));
            if hide {
                let mut page = NetworkPage::for_test(app);
                page.shown(false);
                assert_eq!(page.app.sharing.phase, sharing::Phase::Cancelled);
            } else {
                app.describe(Machine::default(), 0);
                assert_eq!(app.sharing.phase, sharing::Phase::Cancelled);
            }
            assert!(!secret.is_live(now));
        }
    }

    #[test]
    fn captive_actions_settle_without_a_worker_and_ignore_late_receipts() {
        let mut app = App::for_test();
        let mut machine = fixture::described();
        machine.captive = captive::Status {
            available: Some(true),
            enabled: Some(true),
            uri: "http://portal.example/".into(),
            reach: Reach::Portal,
        };
        app.describe(machine, 0);
        assert!(app.begin_captive(captive::Action::SignIn));
        let sequence = app.captive.pending.unwrap().0;
        assert!(!app.begin_captive(captive::Action::Check));
        let mut page = NetworkPage::for_test(app);
        page.settle();
        assert!(page.app.captive.pending.is_none());
        assert!(page.app.captive.result.as_ref().unwrap().is_err());
        assert!(page.app.begin_captive(captive::Action::Check));
        page.describes(Update::CaptiveFinished {
            sequence,
            result: Ok(captive::Outcome::Opened),
        });
        assert!(page.app.captive.pending.is_some());
        page.settle();
        assert!(page.app.captive.pending.is_none());
    }

    #[test]
    fn a_missing_worker_refuses_the_submitting_sheet_without_losing_its_field() {
        let mut app = described_app();
        app.activate(Target::Network(1));
        app.pasted("retained");
        app.activate(Target::SheetJoin);
        let mut page = NetworkPage::for_test(app);
        page.settle();
        let sheet = page.app.sheet.as_ref().unwrap();
        assert_eq!(sheet.field.text(), "retained");
        assert_eq!(sheet.pending, None);
        assert!(sheet.status.contains("unavailable"));
    }

    #[test]
    fn the_connections_and_the_network_activity_are_two_tabs_of_one_page() {
        let (mut page, wakes) = network_page();
        paint(&mut page);
        let inv = page.inventory(128).unwrap();
        let strip = node(&inv, "tab-list", "Network tabs");
        assert_eq!(
            node(&inv, "tab", "Connections")["interaction"]["selected"],
            true
        );
        assert_eq!(
            node(&inv, "tab", "Network activity")["interaction"]["selected"],
            false
        );

        let networking = node(&inv, "switch", "Networking");
        let (strip_top, _) = placed(strip);
        let (top, (x, y)) = placed(networking);
        assert!(top > strip_top, "{networking}");
        let answer = page.inspect(x, y).unwrap();
        assert_eq!(
            answer["nodes"].as_array().unwrap().last().unwrap()["label"],
            "Networking",
            "{answer}"
        );

        page.show(&Show {
            section: "network-activity".into(),
            device: None,
        });
        wakes.recv().unwrap();
        page.poll(None, Instant::now());
        paint(&mut page);
        let inv = page.inventory(128).unwrap();
        assert_eq!(
            node(&inv, "tab", "Network activity")["interaction"]["selected"],
            true
        );
        node(&inv, "button", "Dependency update checks: On");
    }

    #[test]
    fn closing_accounts_for_the_passphrase_sheet() {
        let mut app = described_app();
        app.activate(Target::Network(1));
        let mut page = NetworkPage::for_test(app);
        assert!(
            matches!(page.preclose(), Preclose::Clean),
            "an untouched sheet holds nothing"
        );
        page.app.pasted("typed passphrase");
        assert!(matches!(page.preclose(), Preclose::Unsaved(_)));
        assert!(!page.can_leave());
        page.discard_before_close();
        assert!(page.app.sheet.is_none());
        assert!(matches!(page.preclose(), Preclose::Clean));

        // Save submits the sheet once, through its own checks. With no
        // manager to take it, what was typed stays, still unsaved.
        page.app.activate(Target::Network(1));
        page.app.pasted("typed passphrase");
        page.save_before_close();
        let sheet = page.app.sheet.as_ref().unwrap();
        assert_eq!(sheet.field.text(), "typed passphrase");
        assert!(sheet.status.contains("unavailable"));
        assert!(matches!(page.preclose(), Preclose::Unsaved(_)));

        // While NetworkManager is still checking an accepted join, closing
        // waits, and Don't save does not abandon it.
        page.app.sheet.as_mut().unwrap().attempt = Some(Joined {
            owner: String::new(),
            saved: "/saved/9".into(),
            active: "/active/9".into(),
        });
        assert!(matches!(page.preclose(), Preclose::Saving(_)));
        page.discard_before_close();
        assert!(page.app.sheet.is_some());
        assert!(matches!(page.preclose(), Preclose::Saving(_)));
    }

    #[test]
    fn closing_waits_for_an_admitted_enterprise_save_even_after_its_form_is_cancelled() {
        let mut page = NetworkPage::for_test(fixture::enterprise_window());
        assert!(matches!(page.preclose(), Preclose::Clean));
        page.app.enterprise.as_mut().unwrap().fields[0].set("account@example.test");
        assert!(matches!(page.preclose(), Preclose::Unsaved(_)));
        assert!(!page.can_leave());

        let operation = Operation::new(5, String::new(), b"Neighbour".to_vec());
        {
            let editor = page.app.enterprise.as_mut().unwrap();
            editor.token = 5;
            editor.pending = true;
        }
        page.app.enterprise_operation = Some(operation.clone());
        assert!(matches!(page.preclose(), Preclose::Saving(_)));
        page.app
            .activate(Target::Enterprise(EnterpriseControl::Cancel));
        assert!(page.app.enterprise.is_none());
        assert!(operation.cancelled());
        assert!(matches!(
            page.app.asked().as_slice(),
            [Command::CancelEnterprise { token: 5 }]
        ));
        assert!(
            matches!(page.preclose(), Preclose::Saving(_)),
            "the save outlives its form"
        );
        page.discard_before_close();
        assert!(matches!(page.preclose(), Preclose::Saving(_)));

        operation.record(SavedEdit {
            path: "/saved/5".into(),
            version: 2,
            settings: seeddesk_app_services::dbus::Value::empty_options(),
        });
        operation.settle(CustodyOutcome::Cancelled);
        page.poll(None, Instant::now());
        assert!(page.app.enterprise_operation.is_none());
        assert!(matches!(page.preclose(), Preclose::Clean));

        // A later setup of the same network edits what that save stored
        // rather than storing another profile beside it.
        page.app.activate(Target::Network(1));
        assert!(page.app.enterprise.as_ref().unwrap().pending);
        assert!(matches!(
            page.app.asked().as_slice(),
            [Command::LoadEnterprise { connection, .. }] if connection == "/saved/5"
        ));
    }
}
