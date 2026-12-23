//! Translates window/Wayland events into calls on [`App`].
//! Sound server and driver threads push updates onto window-loop channels rather than the page
//! polling them, because both emit asynchronously.

use std::any::Any;
use std::sync::{Arc, Weak};
use std::time::Instant;

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_widgets::field_input::Input;
use seeddesk_app_widgets::keys::{self, Key};
use seeddesk_app_widgets::scroll_view::Wheel;
use seeddesk_app_window::shell::{self as window_shell, calloop::channel};
use seeddesk_ui::ButtonState;
use seeddesk_ui::TextFieldModifiers;
#[cfg(test)]
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Modifiers};
use smithay_client_toolkit::seat::pointer::{PointerEventKind, BTN_LEFT};

use super::app::{App, Press};
use super::layout::Tab;
use super::{footage, hardware, host};
use crate::activation::Show;
use crate::page::{Page, PageId};
use crate::pages::Environment;

pub struct SoundPage {
    app: App,
    host: Option<host::Host>,
    /// The sound server a recording shows instead of following the
    /// machine's, which answers on this loop ([`footage`]).
    stand_in: Option<footage::Machine>,
    hardware: Option<hardware::Host>,
    /// The interface language the drivers were last asked for labels in.
    hardware_language: &'static str,
    sound_test: Option<seeddesk_sound::diagnostics::Test>,
    test_updates: channel::Sender<(u64, seeddesk_sound::diagnostics::Update)>,
    appearance_reply: Option<EventSoundsSave>,
}

type EventSoundsAnswer = Result<seeddesk_ui::appearance::service::Reply, String>;

/// A save of the event sound setting under way, as the page hears it.
/// Dropping it ends the save's wait.
struct EventSoundsSave {
    answers: std::sync::mpsc::Receiver<EventSoundsAnswer>,
    _listening: Arc<()>,
}

struct EventSoundsReports {
    answers: std::sync::mpsc::SyncSender<EventSoundsAnswer>,
    listening: Weak<()>,
}

impl EventSoundsSave {
    /// Room for both answers a save reports, so reporting never waits.
    fn begin() -> (Self, EventSoundsReports) {
        let (sender, answers) = std::sync::mpsc::sync_channel(2);
        let listening = Arc::new(());
        let reports = EventSoundsReports {
            answers: sender,
            listening: Arc::downgrade(&listening),
        };
        (
            Self {
                answers,
                _listening: listening,
            },
            reports,
        )
    }
}

impl EventSoundsReports {
    fn save(
        self,
        operation: seeddesk_ui::appearance::service::Operation,
        call: impl FnMut(&[u8]) -> Result<Vec<u8>, String>,
        more: impl FnMut() -> bool,
    ) {
        super::app::save_event_sounds(
            operation,
            call,
            more,
            || self.listening.strong_count() > 0,
            |answer| {
                let _ = self.answers.send(answer);
                crate::wake::ring();
            },
        );
    }
}

impl SoundPage {
    /// Takes in every answer of a save that arrived, in order: one still
    /// going on answers again once it settles, which may have happened
    /// already.
    fn hear_event_sounds(&mut self) {
        while let Some(save) = &self.appearance_reply {
            match save.answers.try_recv() {
                Ok(answer) => {
                    let settled = !matches!(
                        answer,
                        Ok(seeddesk_ui::appearance::service::Reply::Pending { .. })
                    );
                    self.app.event_sounds_reply(answer);
                    if settled {
                        self.appearance_reply = None;
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.app.event_sounds_reply(Err(
                        "The event sound setting could not be saved. Try again.".into(),
                    ));
                    self.appearance_reply = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
            }
        }
    }

    fn bind_channel<T: 'static>(
        environment: &Environment,
        received: channel::Channel<T>,
        apply: fn(&mut SoundPage, T),
    ) -> bool {
        environment
            .loop_handle
            .insert_source(
                received,
                move |event, (), window: &mut window_shell::Shell<crate::Settings>| {
                    if let channel::Event::Msg(message) = event {
                        crate::Settings::with_page::<SoundPage>(window, PageId::Sound, |page| {
                            apply(page, message);
                            page.app.dirty
                        });
                    }
                },
            )
            .is_ok()
    }

    pub fn new(text: Text, environment: &Environment) -> Self {
        let mut app = App::new(text);
        let stand_in = footage::recording().then(footage::Machine::new);
        let host = if let Some(machine) = &stand_in {
            app.describes(host::Update::Described(Box::new(machine.world())));
            None
        } else {
            let (updates, told) = channel::channel();
            let host = Self::bind_channel(environment, told, |page, update| {
                page.app.describes(update);
            })
            .then(|| host::start(&updates).ok())
            .flatten();
            if host.is_none() {
                eprintln!("settings: the sound server cannot be followed from this window");
            }
            host
        };
        let (reports, heard) = channel::channel();
        let hardware_language = seeddesk_app_services::regional::preferences()
            .language
            .tag();
        let hardware = Self::bind_channel(environment, heard, |page, heard| {
            // An outcome reaches the page at once, never held back with the
            // snapshots a resting pointer holds.
            match heard {
                hardware::Heard::Report(report) => {
                    page.plug(&report.devices);
                    page.app.hardware_report(report);
                }
                hardware::Heard::Outcome(outcome) => page.app.hardware_outcome(*outcome),
            }
        })
        .then(|| hardware::start(&reports, hardware_language).ok())
        .flatten();
        if hardware.is_none() {
            eprintln!("settings: the device controls cannot be followed from this window");
        }
        let (test_updates, test_events) = channel::channel();
        Self::bind_channel(environment, test_events, |page, (token, update)| {
            page.app.sound_test_update(token, update);
        });
        Self {
            app,
            host,
            stand_in,
            hardware,
            hardware_language,
            sound_test: None,
            test_updates,
            appearance_reply: None,
        }
    }

    /// In a recording, plugs the stand-in's card in for every USB device a
    /// driver offers, before the page places the device's controls.
    fn plug(&mut self, devices: &[hardware::Offered]) {
        if let Some(machine) = &mut self.stand_in {
            if machine.plug(devices) {
                self.app
                    .describes(host::Update::Described(Box::new(machine.world())));
            }
        }
    }

    /// Hand the sound server and the drivers whatever the page has asked of
    /// them.
    fn settle(&mut self) {
        if let Some(order) = self.app.test_outbox.take() {
            // Dropping closes any prior test before starting the next one.
            self.sound_test = None;
            let updates = self.test_updates.clone();
            let token = order.token;
            let report = move |update| {
                let _ = updates.send((token, update));
            };
            use super::app::TestOperation;
            use seeddesk_sound::diagnostics::Test;
            let started = match order.operation {
                TestOperation::Microphone(device) => Some(Test::microphone(
                    seeddesk_sound::socket_path(),
                    device,
                    report,
                )),
                TestOperation::Speaker(device, position) => Some(Test::speaker(
                    seeddesk_sound::socket_path(),
                    device,
                    position,
                    report,
                )),
                TestOperation::Stop => None,
            };
            if let Some(started) = started {
                match started {
                    Ok(test) => self.sound_test = Some(test),
                    Err(error) => self.app.sound_test_update(
                        token,
                        seeddesk_sound::diagnostics::Update::Failed(error.to_string()),
                    ),
                }
            }
        }
        self.hear_event_sounds();
        if let Some(request) = self.app.appearance_outbox.take() {
            let (save, reports) = EventSoundsSave::begin();
            match std::thread::Builder::new()
                .name("event-sounds-setting".into())
                .spawn(move || {
                    let until = std::time::Instant::now() + super::app::EVENT_SOUNDS_SAVE_BUDGET;
                    reports.save(
                        request.operation,
                        seeddesk_app_services::desktop_service::call,
                        || std::time::Instant::now() < until,
                    );
                }) {
                Ok(_) => self.appearance_reply = Some(save),
                Err(error) => self.app.event_sounds_reply(Err(format!(
                    "The event sound setting could not be saved: {error}"
                ))),
            }
        }
        let orders = std::mem::take(&mut self.app.outbox);
        if let Some(machine) = &mut self.stand_in {
            for order in &orders {
                for update in machine.carry_out(order) {
                    self.app.describes(update);
                }
            }
        } else if let Some(host) = &self.host {
            for order in orders {
                host.ask(order);
            }
        }
        let orders = std::mem::take(&mut self.app.hardware_outbox);
        if let Some(hardware) = &self.hardware {
            // Labels come from the drivers, in the language they were asked
            // for; a person who changed it is asked for in the new one.
            let language = seeddesk_app_services::regional::preferences()
                .language
                .tag();
            if language != self.hardware_language {
                hardware.language(language);
                self.hardware_language = language;
            }
            for order in orders {
                hardware.ask(order);
            }
        }
    }
}

/// The tab a catalog setting is on. What is said of sound as a whole — its volume, its mute and the
/// desktop's own sounds — stands with the outputs, where the page opens.
fn tab_of(setting: &str) -> Option<Tab> {
    Some(match setting {
        "Event sounds" | "Background sounds" | "Typing sounds" | "Volume" | "Mute" | "Outputs"
        | "Speakers" | "Headphones" | "Balance" | "Connector" | "Default device" => Tab::Outputs,
        "Inputs" | "Microphone" | "Device controls" | "Monitors" => Tab::Inputs,
        "Playing applications" => Tab::Playback,
        "Listening" => Tab::Recording,
        "Arrangement" | "Cards" => Tab::Cards,
        _ => return None,
    })
}

/// One key, as this page understands it, read through the vocabulary every
/// window shares, so the keypad's movement keys move here as the main
/// block's do.
fn press_of(keysym: u32, utf8: Option<&str>, modifiers: TextFieldModifiers) -> Option<Press> {
    if modifiers.logo || modifiers.alt {
        return None;
    }
    if modifiers.control {
        // Ctrl+Tab walks the tabs as it does on every page that has them.
        return (Key::from_keysym(keysym) == Some(Key::Tab)).then_some(if modifiers.shift {
            Press::PreviousTab
        } else {
            Press::NextTab
        });
    }
    let (key, typed) = keys::pressed(keysym, utf8, modifiers)?;
    Some(match key {
        Key::Up => Press::Up,
        Key::Down => Press::Down,
        Key::Left => Press::Left,
        Key::Right => Press::Right,
        Key::PageUp => Press::PageUp,
        Key::PageDown => Press::PageDown,
        Key::Home => Press::Home,
        Key::End => Press::End,
        Key::Enter => Press::Enter,
        Key::Escape => Press::Escape,
        Key::Delete => Press::Delete,
        Key::Tab if modifiers.shift => Press::PreviousTab,
        Key::Tab => Press::NextTab,
        Key::Character => {
            let letter = typed?.chars().next()?;
            if letter == ' ' {
                // Space presses what has the keys, as Enter does.
                Press::Enter
            } else {
                Press::Letter(letter.to_lowercase().next().unwrap_or(letter))
            }
        }
        _ => return None,
    })
}

impl Page for SoundPage {
    /// The panel the page's cursor is on — a device, a program's stream, a
    /// card or a driver's controls — as far as the list shows it.
    fn focus_geometry(&self) -> Option<seeddesk_ui::accessibility::geometry::FocusGeometry> {
        let (subject, shown) = self.app.focus_area()?;
        Some(crate::page::focus_at(format!("{subject:?}"), shown))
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

    fn poll(&mut self, _: Option<&mut Input>, _: Instant) -> bool {
        self.settle();
        self.app.dirty
    }

    fn paint(&mut self, canvas: &mut Canvas) {
        self.app.draw(canvas);
        self.app.dirty = false;
    }

    fn key(&mut self, _: &mut Input, event: &KeyEvent, modifiers: Modifiers) -> bool {
        let press = seeddesk_app_widgets::keys::KeyPress::read(
            event.keysym.raw(),
            event.utf8.as_deref(),
            keys::modifiers(modifiers),
        );
        if let Some(c) = self
            .app
            .command_table()
            .matching(&press, event.keysym.raw())
        {
            let action = c.action;
            let changed = self.app.run_table_command(action);
            self.settle();
            return changed;
        }

        let Some(press) = press_of(
            event.keysym.raw(),
            event.utf8.as_deref(),
            keys::modifiers(modifiers),
        ) else {
            return false;
        };
        self.app.key(press, modifiers.shift);
        self.settle();
        self.app.dirty
    }

    fn keyboard_focus(&mut self, _: &mut Input, _: bool) -> bool {
        false
    }

    fn shown(&mut self, shown: bool) {
        if !shown {
            self.app.stop_sound_test();
            self.sound_test = None;
            self.settle();
        }
    }

    fn pointer(
        &mut self,
        _: &mut Input,
        kind: &PointerEventKind,
        (x, y): (f64, f64),
        _: Modifiers,
    ) -> bool {
        match kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.app.pointer_moved(x, y);
            }
            PointerEventKind::Leave { .. } => self.app.pointer_left(),
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                self.app.pressed(x, y);
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                self.app.released(x, y);
            }
            PointerEventKind::Axis { vertical, .. } => self.app.wheel(Wheel::of(vertical)),
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => {}
        }
        self.settle();
        self.app.dirty
    }

    fn reveal(&mut self, setting: &str) -> bool {
        let Some(tab) = tab_of(setting) else {
            return false;
        };
        self.app.show_tab(tab);
        self.settle();
        true
    }

    fn show(&mut self, ask: &Show) -> bool {
        self.app.show_section(ask);
        self.app.dirty
    }

    fn hovered_button_state(&mut self) -> Option<ButtonState> {
        self.app.pointer_state()
    }

    fn inspect(&mut self, x: f64, y: f64) -> Option<serde_json::Value> {
        serde_json::to_value(super::inspect::answer(&mut self.app, x, y)?).ok()
    }

    fn inventory(&mut self, max_nodes: u32) -> Option<serde_json::Value> {
        serde_json::to_value(super::inspect::inventory(&mut self.app, max_nodes)).ok()
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::{press_of, tab_of, Keysym, Press, Tab};
    use crate::page::{entry, PageId};
    use seeddesk_settings_ui::test_support::{CTRL, PLAIN, SHIFT};

    fn page_of(app: super::App) -> super::SoundPage {
        let (test_updates, _events) = super::channel::channel();
        super::SoundPage {
            app,
            host: None,
            stand_in: None,
            hardware: None,
            hardware_language: "en",
            sound_test: None,
            test_updates,
            appearance_reply: None,
        }
    }

    #[test]
    fn the_magnifier_follows_the_panel_the_cursor_is_on() {
        use super::footage::Machine;
        use super::host::Update;
        use crate::page::Page as _;
        let machine = Machine::new();
        let mut app = super::App::new(super::Text::new().unwrap());
        app.describes(Update::Described(Box::new(machine.world())));
        app.resize(900, 700);
        let mut page = page_of(app);
        assert_eq!(page.focus_geometry(), None, "no panel has the cursor yet");
        let mut seen = Vec::new();
        for _ in 0..2 {
            page.app.key(Press::Down, false);
            let geometry = page.focus_geometry().expect("the cursor is on a panel");
            assert!(geometry.valid(), "{geometry:?}");
            let (subject, shown) = page.app.focus_area().unwrap();
            assert_eq!(geometry.target, format!("{subject:?}"));
            let area = geometry.rectangle.expect("the panel is in the list");
            let shown = shown.unwrap();
            assert_eq!(
                (area.x, area.y, area.width, area.height),
                (shown.x, shown.y, shown.width, shown.height)
            );
            seen.push((geometry.target, area.y));
        }
        assert!(
            seen[0].0 != seen[1].0 && seen[0].1 < seen[1].1,
            "the cursor, and the magnifier with it, went down a panel: {seen:?}"
        );
    }

    #[test]
    fn a_recorded_page_asks_its_stand_in_and_hears_it_at_once() {
        use super::footage::Machine;
        use super::host::{Order, Update};
        use seeddesk_sound::{Command, DeviceKind};

        let machine = Machine::new();
        let mut app = super::App::new(super::Text::new().unwrap());
        app.describes(Update::Described(Box::new(machine.world())));
        let mut page = page_of(app);
        page.stand_in = Some(machine);
        let order = Order::named_in(
            &page.stand_in.as_ref().unwrap().world(),
            1,
            Command::DeviceMute {
                kind: DeviceKind::Output,
                index: 0,
                muted: true,
            },
        )
        .unwrap();
        page.app.outbox.push(order);
        page.settle();
        assert!(page.app.outbox.is_empty());
        let world = page.stand_in.as_ref().unwrap().world();
        assert!(world.device(DeviceKind::Output, 0).unwrap().muted);
        assert_eq!(world.applied, 1);
    }

    /// A save that reported Pending and then settled before the page next
    /// looked is heard to its end in that one look.
    #[test]
    fn one_look_hears_every_answer_of_a_save() {
        use super::{App, EventSoundsSave, Text};
        use seeddesk_ui::appearance::service::{Operation, Reply};
        let mut page = page_of(App::new(Text::new().unwrap()));
        let (save, reports) = EventSoundsSave::begin();
        page.appearance_reply = Some(save);
        let mut asked = 0;
        reports.save(
            Operation::Query,
            |_| {
                asked += 1;
                let reply = if asked == 1 {
                    Reply::Pending { job: 9 }
                } else {
                    Reply::Saved {
                        snapshot: Default::default(),
                    }
                };
                Ok(serde_json::to_vec(&reply).unwrap())
            },
            || false,
        );
        assert_eq!(asked, 2);
        page.hear_event_sounds();
        assert!(page.appearance_reply.is_none(), "the save has settled");
        assert!(!page.app.event_sounds_saving());
    }

    /// A save nobody listens to any more asks the desktop nothing further,
    /// whether the page went during the first request, while it waited, or
    /// in the wait after it said the save goes on.
    #[test]
    fn a_save_ends_once_the_page_no_longer_listens() {
        use super::EventSoundsSave;
        use seeddesk_ui::appearance::service::{Operation, Reply};
        for (leaves_at, patient) in [(1, true), (2, true), (1, false), (2, false), (3, false)] {
            let (save, reports) = EventSoundsSave::begin();
            let mut save = Some(save);
            let mut asked = 0;
            reports.save(
                Operation::Query,
                |_| {
                    asked += 1;
                    if asked == leaves_at {
                        save = None;
                    }
                    // Bounds the wait were it to go on regardless.
                    let reply = if asked < 6 {
                        Reply::Pending { job: 9 }
                    } else {
                        Reply::Saved {
                            snapshot: Default::default(),
                        }
                    };
                    Ok(serde_json::to_vec(&reply).unwrap())
                },
                || patient,
            );
            assert_eq!(asked, leaves_at, "patient: {patient}");
        }
    }

    #[test]
    fn leaving_the_sound_page_stops_its_test_but_keyboard_focus_does_not() {
        use super::{App, Input, Page as _, Text};
        use crate::pages::sound::{fixture, host::Update};
        use seeddesk_app_widgets::field_input::Clipboard;
        let mut app = App::new(Text::new().unwrap());
        app.describes(Update::Described(Box::new(fixture::machine())));
        app.start_microphone_test(0);
        assert!(app.test_state().unwrap().active);
        let mut page = page_of(app);
        let mut input = Input::new(Clipboard::default());
        page.keyboard_focus(&mut input, false);
        page.shown(true);
        assert!(page.app.test_state().unwrap().active);
        page.shown(false);
        assert!(page.app.test_state().is_none());
        assert!(
            page.app.test_outbox.is_none(),
            "Stop was handed to the adapter"
        );
        assert!(page.sound_test.is_none());
        page.shown(true);
        assert!(
            page.app.test_state().is_none(),
            "showing the page never reconnects a test"
        );
    }

    #[test]
    fn every_sound_setting_the_search_finds_opens_the_tab_it_is_on() {
        use crate::page::Page as _;
        for setting in entry(PageId::Sound).settings {
            assert!(tab_of(setting).is_some(), "{setting}");
        }
        let mut page = page_of(super::App::new(super::Text::new().unwrap()));
        for (setting, tab) in [
            ("Playing applications", Tab::Playback),
            ("Arrangement", Tab::Cards),
            ("Cards", Tab::Cards),
            ("Listening", Tab::Recording),
            ("Outputs", Tab::Outputs),
            ("Inputs", Tab::Inputs),
            ("Speakers", Tab::Outputs),
            ("Microphone", Tab::Inputs),
            ("Headphones", Tab::Outputs),
        ] {
            assert!(page.reveal(setting), "{setting}");
            assert_eq!(page.app.tab, tab, "{setting}");
        }
        assert!(!page.reveal("Sound"), "no setting of that name");
        assert_eq!(page.app.tab, Tab::Outputs);
    }

    #[test]
    fn letters_and_navigation_are_read_after_command_chords() {
        assert_eq!(
            press_of(Keysym::m.raw(), Some("M"), PLAIN),
            Some(Press::Letter('m'))
        );
        assert_eq!(
            press_of(Keysym::Tab.raw(), None, PLAIN),
            Some(Press::NextTab)
        );
        assert_eq!(
            press_of(Keysym::ISO_Left_Tab.raw(), None, SHIFT),
            Some(Press::PreviousTab)
        );
        assert_eq!(
            press_of(Keysym::space.raw(), Some(" "), PLAIN),
            Some(Press::Enter)
        );
        assert_eq!(press_of(Keysym::r.raw(), Some("\u{12}"), CTRL), None);
        assert_eq!(press_of(Keysym::m.raw(), None, CTRL), None);
        assert_eq!(
            press_of(Keysym::Tab.raw(), None, CTRL),
            Some(Press::NextTab)
        );
        let back = seeddesk_ui::TextFieldModifiers {
            shift: true,
            ..CTRL
        };
        for keysym in [Keysym::Tab, Keysym::ISO_Left_Tab] {
            assert_eq!(press_of(keysym.raw(), None, back), Some(Press::PreviousTab));
        }
        let alt = seeddesk_ui::TextFieldModifiers { alt: true, ..CTRL };
        assert_eq!(press_of(Keysym::Tab.raw(), None, alt), None);
    }

    #[test]
    fn the_keypad_moves_through_the_page_as_the_main_keys_do() {
        for (keypad, press) in [
            (Keysym::KP_Up, Press::Up),
            (Keysym::KP_Page_Down, Press::PageDown),
            (Keysym::KP_Home, Press::Home),
            (Keysym::KP_End, Press::End),
            (Keysym::KP_Enter, Press::Enter),
            (Keysym::KP_Delete, Press::Delete),
        ] {
            assert_eq!(
                press_of(keypad.raw(), None, PLAIN),
                Some(press),
                "{keypad:?}"
            );
        }
        assert_eq!(press_of(Keysym::BackSpace.raw(), None, PLAIN), None);
        assert_eq!(press_of(Keysym::Shift_L.raw(), None, PLAIN), None);
    }
}
