//! The real Settings page and shell with a deterministic pairing port.
use crate::page::{Page, PageId};
use crate::pages::bluetooth::bluez::{
    link::{Order, Update},
    pair_worker::{Change, Event as PairEvent, Failure},
    pairing::{Answer, RequestId},
    Ask,
};
#[allow(unused_imports)]
use crate::pages::bluetooth::model::{
    DevicePresentation as _, KindPresentation as _, SnapshotPresentation as _,
    StatePresentation as _,
};
use crate::pages::bluetooth::pair_panel::Effect as PairEffect;
use crate::pages::bluetooth::{
    app::Target,
    bluez::pairing::{Code, Kind, Prompt},
    fixture, BluetoothPage,
};
use crate::test_support::{open_settings_window, page_mut};
use seeddesk_app_window::shell::test::TestWindow;
use seeddesk_settings_connections::pages::bluetooth::adapter::PairControl;
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::seat::pointer::BTN_LEFT;
use std::sync::mpsc;
use std::{cell::RefCell, rc::Rc};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    Start(u64, String, String),
    Answer(RequestId, Answer),
    Cancel(u64),
    Link(Ask),
}
type Log = Rc<RefCell<Vec<Action>>>;
struct Control(u64, Log);
impl PairControl for Control {
    fn respond(&self, id: RequestId, answer: Answer) -> bool {
        self.1.borrow_mut().push(Action::Answer(id, answer));
        true
    }
    fn cancel(&self) {
        self.1.borrow_mut().push(Action::Cancel(self.0));
    }
}
fn window(dirty: bool) -> (TestWindow<crate::Settings>, Log) {
    let (window, log, _) = window_with_orders(dirty);
    (window, log)
}
#[track_caller]
fn window_with_orders(dirty: bool) -> (TestWindow<crate::Settings>, Log, mpsc::Receiver<Order>) {
    let log = Log::default();
    let calls = log.clone();
    let links = log.clone();
    let (asks, orders) = mpsc::channel();
    let mut window = open_settings_window(1000, 820, move |shell, _| {
        let mut app = fixture::app();
        let device = app
            .snapshot
            .devices
            .iter_mut()
            .find(|d| d.path == fixture::HEADSET)
            .unwrap();
        device.paired = false;
        device.connected = false;
        app.selected = Some(fixture::HEADSET.into());
        let ordinary_asks = asks.clone();
        let page = BluetoothPage::controlled(
            app,
            asks,
            Box::new(move |operation, adapter, device, _, _| {
                calls
                    .borrow_mut()
                    .push(Action::Start(operation, adapter, device));
                Ok(Box::new(Control(operation, calls.clone())))
            }),
            Box::new(move |ask| {
                links.borrow_mut().push(Action::Link(ask));
                Ok(())
            }),
            Box::new(move |order| {
                if let crate::pages::bluetooth::bluez::ordinary::Order::Ask(ticket) = order {
                    let _ = ordinary_asks.send(Order::Ask(ticket.ask));
                }
                Ok(())
            }),
        );
        shell.selected = PageId::Bluetooth;
        shell.install_page(PageId::Bluetooth, Box::new(page));
        let (mut appearance, _) = crate::pages::appearance::app::App::controlled();
        if dirty {
            appearance.draft.interface_font = seeddesk_ui::appearance::InterfaceFont::Serif;
        }
        shell.install_page(
            PageId::Appearance,
            Box::new(crate::pages::appearance::AppearancePage::from_app(
                appearance,
            )),
        );
    });
    window.with(|app, desk| {
        app.shell.focus_on(crate::shell::Focus::Page, desk.fields());
        app.shell.keyboard_entered(desk.fields(), true);
    });
    (window, log, orders)
}
#[track_caller]
fn page(window: &mut TestWindow<crate::Settings>) -> &mut BluetoothPage {
    page_mut(window, PageId::Bluetooth)
}

#[test]
fn transfer_attempts_need_a_retained_controller_and_withdrawn_window_close() {
    let (mut window, _) = window(false);
    assert!(!page(&mut window).test_permits_new());
    let workers = seeddesk_app_storage::owned_work::RunWorkers::default();
    page(&mut window).exchange =
        crate::obex::Controller::new(crate::obex::next_owner().unwrap(), workers.clone());
    assert!(page(&mut window).test_permits_new());
    page(&mut window).prepare_close();
    assert!(!page(&mut window).test_permits_new());
    page(&mut window).cancel_close();
    assert!(!page(&mut window).test_permits_new());
    let now = window.now();
    page(&mut window).poll(None, now);
    assert!(page(&mut window).test_permits_new());
    assert!(!page(&mut window).exchange.as_ref().unwrap().busy());
    assert_eq!(workers.retained_for_test(), 0);
}

#[track_caller]
fn remember(window: &mut TestWindow<crate::Settings>) -> u64 {
    press_on_page(window, Target::Remember);
    page(window)
        .active
        .as_ref()
        .expect("Remember started pairing")
        .operation
}
#[track_caller]
fn prompt(window: &mut TestWindow<crate::Settings>, operation: u64, serial: u32, kind: Kind) {
    window.with(|app, _| {
        app.shell
            .page_mut::<BluetoothPage>(PageId::Bluetooth)
            .expect("the Bluetooth page is open")
            .test_pair_event(PairEvent {
                operation,
                change: Change::Prompt(Some(Prompt {
                    id: RequestId { operation, serial },
                    kind,
                })),
            });
    });
}
#[track_caller]
fn finished(window: &mut TestWindow<crate::Settings>, operation: u64, result: Result<(), Failure>) {
    window.with(|app, _| {
        app.shell
            .page_mut::<BluetoothPage>(PageId::Bluetooth)
            .expect("the Bluetooth page is open")
            .test_pair_event(PairEvent {
                operation,
                change: Change::Finished(result),
            });
    });
}

#[test]
fn remember_and_numeric_comparison_use_the_real_settings_input_route() {
    let (mut window, log) = window(false);
    let operation = remember(&mut window);
    assert!(
        matches!(log.borrow().as_slice(), [Action::Start(_, _, device)] if device == fixture::HEADSET)
    );
    prompt(
        &mut window,
        operation,
        10,
        Kind::Compare(Code::number(42).unwrap()),
    );
    assert_eq!(log.borrow().len(), 1, "Remember never confirms a number");
    assert_eq!(
        page(&mut window).app.pairing.as_ref().unwrap().form.focus,
        crate::pages::bluetooth::pair_form::Focus::Cancel
    );
    window.key(Keysym::Tab).key(Keysym::Tab).key(Keysym::Return);
    assert_eq!(
        log.borrow().last(),
        Some(&Action::Answer(
            RequestId {
                operation,
                serial: 10
            },
            Answer::Confirm
        ))
    );
    assert!(
        page(&mut window)
            .app
            .pairing
            .as_ref()
            .unwrap()
            .form
            .prompt
            .is_none(),
        "answered code is transient"
    );
    finished(&mut window, operation, Ok(()));
    assert!(page(&mut window).app.pending().is_empty());
    assert!(page(&mut window).app.pairing.is_none());
}

#[test]
fn a_live_language_refresh_preserves_private_input_and_request_identity() {
    let (mut window, log) = window(false);
    let operation = remember(&mut window);
    prompt(&mut window, operation, 20, Kind::Pin);
    window.type_text("00Ab7");
    let before = page(&mut window)
        .app
        .pairing
        .as_ref()
        .unwrap()
        .form
        .field
        .token();
    crate::service_locale::in_language(seeddesk_locale::Language::German, || {
        window.with(|app, _| app.shell.appearance_changed());
        let panel = page(&mut window).app.pairing.as_ref().unwrap();
        assert_eq!(panel.labels.title, "Bluetooth-Gerät koppeln");
        assert_eq!(panel.form.field.text(), "00Ab7");
        assert_eq!(panel.form.field.token(), before);
        assert_eq!(
            panel.form.prompt.as_ref().unwrap().id,
            RequestId {
                operation,
                serial: 20
            }
        );
        assert!(panel
            .form
            .field
            .composition_context(Default::default())
            .is_none());
        let inventory = serde_json::to_string(&crate::pages::bluetooth::inspect::inventory(
            &page(&mut window).app,
            100,
        ))
        .unwrap();
        assert!(!inventory.contains("00Ab7"));
        assert!(
            !inventory.contains("Remember device"),
            "hidden page actions are absent from modal inventory"
        );
    });
    assert_eq!(
        log.borrow().len(),
        1,
        "language changes send no Bluetooth operation"
    );
}

#[test]
fn late_events_and_answers_cannot_affect_a_new_pair_on_the_same_path() {
    let (mut window, log) = window(false);
    let old = remember(&mut window);
    prompt(&mut window, old, 10, Kind::Pin);
    window.type_text("old-code").key(Keysym::Escape);
    finished(&mut window, old, Err(Failure::Canceled));
    let new = remember(&mut window);
    assert_ne!(old, new);
    prompt(&mut window, new, 10, Kind::Passkey);
    window.type_text("000009");
    finished(&mut window, old, Ok(()));
    prompt(
        &mut window,
        old,
        99,
        Kind::Compare(Code::number(42).unwrap()),
    );
    let count = log.borrow().len();
    page(&mut window).test_pair_effect(Some(PairEffect::Answer(
        RequestId {
            operation: old,
            serial: 10,
        },
        Answer::Confirm,
    )));
    let panel = page(&mut window).app.pairing.as_ref().unwrap();
    assert_eq!(panel.form.field.text(), "000009");
    assert_eq!(panel.form.operation, new);
    assert_eq!(log.borrow().len(), count);
    assert_eq!(page(&mut window).app.pending().len(), 1);
}

#[test]
fn focus_loss_keeps_the_pairing_and_answering_waits_for_the_keyboard() {
    let (mut window, log) = window(false);
    let operation = remember(&mut window);
    prompt(&mut window, operation, 20, Kind::Pin);
    window.type_text("123");
    window.focus(false);
    let panel = page(&mut window).app.pairing.as_ref().unwrap();
    assert!(!panel.form.revoked);
    assert_eq!(panel.form.field.text(), "123");
    assert!(page(&mut window).active.as_ref().unwrap().revoked.is_none());
    assert!(!log.borrow().iter().any(|a| matches!(a, Action::Cancel(_))));

    prompt(
        &mut window,
        operation,
        21,
        Kind::Compare(Code::number(42).unwrap()),
    );
    assert!(
        page(&mut window)
            .app
            .pairing
            .as_ref()
            .unwrap()
            .form
            .prompt
            .is_some(),
        "a question arriving without the keyboard waits in the dialog"
    );
    let area = crate::shell::layout::page(&window.app().shell);
    let page_ref = page(&mut window);
    let accept = page_ref
        .app
        .pairing
        .as_ref()
        .unwrap()
        .layout(&page_ref.app.text)
        .buttons[2];
    window
        .move_to(
            f64::from(area.x + accept.centre_x()),
            f64::from(area.y + accept.centre_y()),
        )
        .press(BTN_LEFT)
        .release(BTN_LEFT);
    assert!(!log
        .borrow()
        .iter()
        .any(|a| matches!(a, Action::Answer(..) | Action::Cancel(_))));
    assert!(page(&mut window)
        .app
        .pairing
        .as_ref()
        .unwrap()
        .form
        .prompt
        .is_some());

    window.focus(true);
    window
        .move_to(
            f64::from(area.x + accept.centre_x()),
            f64::from(area.y + accept.centre_y()),
        )
        .press(BTN_LEFT)
        .release(BTN_LEFT);
    assert_eq!(
        log.borrow().last(),
        Some(&Action::Answer(
            RequestId {
                operation,
                serial: 21
            },
            Answer::Confirm
        ))
    );
}

#[test]
fn a_close_question_revokes_authority_and_erases_the_code() {
    let (mut window, log) = window(true);
    let operation = remember(&mut window);
    prompt(&mut window, operation, 20, Kind::Pin);
    window.type_text("private-canary");
    window.ask_to_close();
    assert!(window.app().shell.leaving.asking());
    let panel = page(&mut window).app.pairing.as_ref().unwrap();
    assert!(panel.form.revoked);
    assert!(panel.form.field.is_empty());
    assert!(panel.form.prompt.is_none());
    assert_eq!(
        log.borrow()
            .iter()
            .filter(|a| **a == Action::Cancel(operation))
            .count(),
        1
    );
    prompt(&mut window, operation, 21, Kind::Pin);
    assert!(page(&mut window)
        .app
        .pairing
        .as_ref()
        .unwrap()
        .form
        .prompt
        .is_none());
    finished(&mut window, operation, Err(Failure::Canceled));
    assert_eq!(
        page(&mut window).app.status().text,
        "Pairing stopped because Settings was asked to close."
    );
}

#[test]
fn the_newest_device_loss_revokes_a_question_before_any_visual_refresh() {
    let (mut window, log) = window(false);
    let operation = remember(&mut window);
    prompt(&mut window, operation, 20, Kind::Pin);
    window.type_text("private-canary");
    let mut lost = page(&mut window).app.snapshot.clone();
    lost.devices.clear();
    page(&mut window).test_radio_update(Update::Seen(Box::new(lost)));
    assert_eq!(
        page(&mut window).active.as_ref().unwrap().revoked,
        Some(Failure::DeviceGone)
    );
    assert!(page(&mut window)
        .app
        .pairing
        .as_ref()
        .unwrap()
        .form
        .field
        .is_empty());
    assert_eq!(log.borrow().last(), Some(&Action::Cancel(operation)));
}

#[test]
fn pairing_cannot_start_for_a_different_selection() {
    let (mut window, log) = window(false);
    let page = page(&mut window);
    let ask = Ask::Remember {
        device: fixture::MOUSE.into(),
        address: "77:88:99:AA:BB:CC".into(),
        label: "Test".into(),
    };
    page.test_begin_pair(ask);
    assert!(log.borrow().is_empty());
    assert!(page.app.pending().is_empty());
    assert!(page.app.pairing.is_none());
    assert_eq!(
        page.app.status().text,
        "The Bluetooth device or adapter is no longer available. Try again."
    );
}

#[test]
fn pairing_starts_without_the_keyboard() {
    let (mut window, log) = window(false);
    window.focus(false);
    remember(&mut window);
    assert!(matches!(log.borrow().as_slice(), [Action::Start(..)]));
}

#[test]
fn the_real_page_submits_pin_and_passkey_text_without_filtering_it_into_the_device_list() {
    for (kind, value) in [(Kind::Pin, "00Ab7"), (Kind::Passkey, "000042")] {
        let (mut window, log) = window(false);
        let operation = remember(&mut window);
        let filter = page(&mut window).app.filter.text().to_owned();
        prompt(&mut window, operation, 20, kind);
        window.type_text(value).key(Keysym::Return);
        assert_eq!(
            log.borrow().last(),
            Some(&Action::Answer(
                RequestId {
                    operation,
                    serial: 20
                },
                Answer::Input(Code::pin(value).unwrap())
            ))
        );
        assert_eq!(page(&mut window).app.filter.text(), filter);
        assert!(page(&mut window)
            .app
            .pairing
            .as_ref()
            .unwrap()
            .form
            .field
            .is_empty());
    }
}

#[test]
fn displayed_keyboard_codes_keep_zero_padding_and_live_progress_without_an_answer() {
    let (mut window, log) = window(false);
    let operation = remember(&mut window);
    for entered in [0, 3, 6] {
        prompt(
            &mut window,
            operation,
            20,
            Kind::DisplayPasskey {
                code: Code::number(9).unwrap(),
                entered,
            },
        );
        let panel = page(&mut window).app.pairing.as_ref().unwrap();
        assert_eq!(
            panel.labels.progress,
            format!("Keys entered: {entered} of 6.")
        );
        assert_eq!(
            panel.form.prompt.as_ref().unwrap().kind,
            Kind::DisplayPasskey {
                code: Code::number(9).unwrap(),
                entered
            }
        );
        assert!(!panel.form.can_accept());
    }
    assert_eq!(log.borrow().len(), 1);
}

#[test]
fn live_keyboard_progress_does_not_swallow_a_held_cancel_press() {
    let (mut window, log) = window(false);
    let operation = remember(&mut window);
    prompt(
        &mut window,
        operation,
        20,
        Kind::DisplayPasskey {
            code: Code::number(9).unwrap(),
            entered: 1,
        },
    );
    let area = crate::shell::layout::page(&window.app().shell);
    let page = page(&mut window);
    let button = page
        .app
        .pairing
        .as_ref()
        .unwrap()
        .layout(&page.app.text)
        .buttons[0];
    window
        .move_to(
            f64::from(area.x + button.centre_x()),
            f64::from(area.y + button.centre_y()),
        )
        .press(BTN_LEFT);
    prompt(
        &mut window,
        operation,
        20,
        Kind::DisplayPasskey {
            code: Code::number(9).unwrap(),
            entered: 2,
        },
    );
    window.release(BTN_LEFT);
    assert_eq!(log.borrow().last(), Some(&Action::Cancel(operation)));
}

#[test]
fn leaving_the_page_cancels_even_when_search_already_took_its_keyboard() {
    for search_first in [false, true] {
        let (mut window, log) = window(false);
        let operation = remember(&mut window);
        prompt(&mut window, operation, 20, Kind::Pin);
        window.type_text("private-canary");
        if search_first {
            window.chord(seeddesk_app_window::shell::test::CTRL, Keysym::f);
        }
        window.with(|app, desk| {
            let mut never_open =
                |_| -> Box<dyn Page> { panic!("the fixture page is already open") };
            app.shell
                .select(PageId::Appearance, desk.fields(), &mut never_open);
        });
        assert!(page(&mut window)
            .app
            .pairing
            .as_ref()
            .unwrap()
            .form
            .field
            .is_empty());
        assert!(page(&mut window).active.as_ref().unwrap().revoked.is_some());
        assert_eq!(
            log.borrow()
                .iter()
                .filter(|a| **a == Action::Cancel(operation))
                .count(),
            1
        );
    }
}

fn press_on_page(window: &mut TestWindow<crate::Settings>, target: Target) {
    let area = crate::shell::layout::page(&window.app().shell);
    let (x, y) = fixture::centre_of(&page(window).app, target);
    window
        .move_to(x + f64::from(area.x), y + f64::from(area.y))
        .press(BTN_LEFT)
        .release(BTN_LEFT);
}

fn links(log: &Log) -> Vec<Ask> {
    log.borrow()
        .iter()
        .filter_map(|action| match action {
            Action::Link(ask) => Some(ask.clone()),
            _ => None,
        })
        .collect()
}

/// One Device1.Connect held the status connection for about a minute. It
/// now runs on a connection of its own, and the status thread is asked to
/// read as soon as it answers.
#[test]
fn connecting_leaves_the_status_thread_free_and_rereads_when_it_answers() {
    let (mut window, log, orders) = window_with_orders(false);
    page(&mut window).app.selected = Some(fixture::MOUSE.into());
    press_on_page(&mut window, Target::Connect);
    let connect = links(&log);
    assert!(
        matches!(connect.as_slice(), [Ask::Connect { device, .. }] if device == fixture::MOUSE)
    );
    assert!(
        orders.try_recv().is_err(),
        "nothing went to the status thread"
    );
    assert!(page(&mut window).app.enabled(Target::Search));
    assert!(page(&mut window).app.enabled(Target::Power));

    window.advance(std::time::Duration::from_secs(6));
    assert_eq!(
        page(&mut window).app.status().text,
        "Still trying to connect to Desk Mouse\u{2026}"
    );
    press_on_page(&mut window, Target::Connect);
    let cancel = links(&log);
    assert!(
        matches!(&cancel[1], Ask::CancelConnect { device, .. } if device == fixture::MOUSE),
        "Cancel disconnects the device the connection is for: {cancel:?}"
    );
    page(&mut window).test_radio_update(Update::Settled {
        ask: connect[0].clone(),
        refusal: Some(crate::pages::bluetooth::bluez::Trouble::Canceled.sentence("Desk Mouse")),
    });
    assert_eq!(orders.try_recv(), Ok(Order::Ask(Ask::Refresh)));
}

/// Pressing Connect on an unpaired headset paired it without letting it come
/// back on its own. Pair remembers it and then connects it.
#[test]
fn pairing_an_unpaired_device_remembers_it_and_then_connects() {
    let (mut window, log) = window(false);
    assert_eq!(page(&mut window).app.connect_label(), "Pair");
    press_on_page(&mut window, Target::Connect);
    let operation = page(&mut window)
        .active
        .as_ref()
        .expect("Pair started the pairing worker")
        .operation;
    assert!(matches!(
        page(&mut window).active.as_ref().unwrap().ask,
        Ask::Pair { .. }
    ));
    assert!(
        links(&log).is_empty(),
        "nothing connects before the pairing ends"
    );
    finished(&mut window, operation, Ok(()));
    assert!(
        matches!(links(&log).as_slice(), [Ask::Connect { device, .. }] if device == fixture::HEADSET)
    );
}

#[test]
fn a_pairing_that_cannot_reach_the_device_says_what_to_try() {
    let (mut window, log) = window(false);
    let operation = remember(&mut window);
    finished(
        &mut window,
        operation,
        Err(Failure::Link(
            crate::pages::bluetooth::bluez::Trouble::NotSetUp,
        )),
    );
    assert_eq!(
        page(&mut window).app.status().text,
        "Studio Headset answered, but the connection could not be set up. Switch Bluetooth off and on, then try again."
    );
    assert!(links(&log).is_empty(), "Remember alone never connects");
}

#[test]
fn who_ended_a_pairing_is_said_apart() {
    for (failure, said) in [
        (Failure::Canceled, "You cancelled the pairing."),
        (
            Failure::RemoteCanceled,
            "Studio Headset cancelled the pairing.",
        ),
        (
            Failure::Ended,
            "Pairing with Studio Headset ended before it finished. Try again.",
        ),
        (
            Failure::Left,
            "Pairing stopped because you left the Bluetooth page.",
        ),
    ] {
        let (mut window, _) = window(false);
        let operation = remember(&mut window);
        finished(&mut window, operation, Err(failure));
        assert_eq!(page(&mut window).app.status().text, said);
    }
}

#[test]
fn putting_the_page_away_stops_the_search_and_pauses_the_status_thread() {
    let (mut window, _, orders) = window_with_orders(false);
    assert!(page(&mut window).app.searching());
    page(&mut window).shown(false);
    let told = orders.try_iter().collect::<Vec<_>>();
    assert!(
        matches!(
            told.as_slice(),
            [
                Order::Ask(Ask::Search { on: false, .. }),
                Order::Watch(false)
            ]
        ),
        "{told:?}"
    );
    page(&mut window).shown(false);
    assert!(orders.try_recv().is_err(), "told once");
    page(&mut window).shown(true);
    assert_eq!(orders.try_iter().collect::<Vec<_>>(), [Order::Watch(true)]);
}

#[test]
fn forget_asks_before_anything_is_removed() {
    let (mut window, _, orders) = window_with_orders(false);
    page(&mut window).app.selected = Some(fixture::MOUSE.into());
    press_on_page(&mut window, Target::Forget);
    assert!(page(&mut window).app.forgetting.is_some());
    assert!(orders.try_recv().is_err());
    window.key(Keysym::Escape);
    assert!(page(&mut window).app.forgetting.is_none());
    assert!(orders.try_recv().is_err(), "Escape forgets nothing");
    press_on_page(&mut window, Target::Forget);
    window.key(Keysym::Left).key(Keysym::Return);
    assert!(matches!(
        orders.try_recv(),
        Ok(Order::Ask(Ask::Forget { device, .. })) if device == fixture::MOUSE
    ));
}

#[test]
fn a_bluetooth_search_result_opens_the_file_transfers_or_the_devices() {
    let (mut window, _) = window(false);
    let shows_files = |window: &mut TestWindow<crate::Settings>| {
        page(window)
            .commands()
            .commands
            .iter()
            .any(|command| command.name == crate::localization::text("File transfers"))
    };
    let devices = shows_files(&mut window);
    for setting in ["File transfers", "Send files", "Receive files"] {
        assert!(page(&mut window).reveal(setting), "{setting}");
        assert_ne!(shows_files(&mut window), devices, "{setting}");
        assert!(!page(&mut window).reveal(setting), "they already show");
        assert!(page(&mut window).reveal("Pair"), "back to the devices");
        assert_eq!(shows_files(&mut window), devices);
    }
}
