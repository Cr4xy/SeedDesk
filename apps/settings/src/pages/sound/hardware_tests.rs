use super::*;
use crate::pages::sound::fixture::{
    desk_microphone, machine, machine_with_microphone, Scratch, MICROPHONE_CARD, MICROPHONE_INPUT,
};
use seeddesk_app_services::device_controls::{Asked, Peer, Server};
use std::sync::mpsc;

fn usb_of_cards(card: u32) -> Option<PathBuf> {
    (card == MICROPHONE_CARD).then(|| PathBuf::from(desk_microphone().device.usb.unwrap().sysfs))
}

#[test]
fn a_device_stands_beside_the_input_its_usb_device_carries() {
    let placed = place(
        &[desk_microphone()],
        &machine_with_microphone(),
        &usb_of_cards,
    );
    assert_eq!(
        placed[0].beside,
        Some((DeviceKind::Input, MICROPHONE_INPUT))
    );
}

#[test]
fn without_its_usb_device_a_device_is_found_by_the_serial_its_card_states() {
    let placed = place(&[desk_microphone()], &machine_with_microphone(), &|_| None);
    assert_eq!(
        placed[0].beside,
        Some((DeviceKind::Input, MICROPHONE_INPUT))
    );
}

#[test]
fn a_device_with_no_card_or_an_ambiguous_one_stands_on_its_own() {
    assert_eq!(
        place(&[desk_microphone()], &machine(), &|_| None)[0].beside,
        None,
        "no card is this device"
    );
    let mut nameless = desk_microphone();
    nameless.device.usb = None;
    assert_eq!(
        place(&[nameless], &machine_with_microphone(), &usb_of_cards)[0].beside,
        None,
        "a device that says no USB device is placed nowhere"
    );
    let mut twin = desk_microphone();
    twin.number += 1;
    twin.key.device = "microphone-14".to_owned();
    let placed = place(
        &[desk_microphone(), twin],
        &machine_with_microphone(),
        &usb_of_cards,
    );
    assert!(
        placed.iter().all(|placement| placement.beside.is_none()),
        "two devices claiming one card stand on their own"
    );
}

#[test]
fn a_device_whose_card_has_no_input_stands_beside_its_output() {
    let mut world = machine_with_microphone();
    let input = world.inputs.pop().unwrap();
    world.outputs.push(seeddesk_sound::protocol::DeviceInfo {
        index: 9,
        name: "alsa_output.usb-Example_Desk_Microphone-00".to_owned(),
        ..input
    });
    let placed = place(&[desk_microphone()], &world, &usb_of_cards);
    assert_eq!(placed[0].beside, Some((DeviceKind::Output, 9)));
}

#[test]
fn a_change_shows_on_the_window_s_copy_only_when_the_control_can_hold_it() {
    let mut offered = desk_microphone();
    offered.apply(&Request {
        control: "monitor".to_owned(),
        value: Value::Integer(40),
    });
    assert_eq!(offered.value("monitor"), Some(&Value::Integer(40)));
    offered.apply(&Request {
        control: "monitor".to_owned(),
        value: Value::Integer(400),
    });
    assert_eq!(offered.value("monitor"), Some(&Value::Integer(40)));
}

#[test]
fn a_report_confirms_an_order_only_while_its_connection_offers_the_healthy_device() {
    let offered = desk_microphone();
    let key = offered.key.clone();
    let report = |devices, applied: &[(u64, u64)]| Report {
        devices,
        applied: applied.iter().copied().collect(),
    };

    let current = report(vec![offered.clone()], &[(key.connection, 3)]);
    assert!(current.includes(&key, 3));
    assert!(current.confirms(&key, 3));
    assert!(!current.includes(&key, 4));
    assert!(!current.confirms(&key, 4));

    // A restarted driver drops the old connection: pending state clears via
    // `includes`, but the replacement report does not confirm the old order.
    let mut replacement = offered.clone();
    replacement.key.connection += 1;
    let replaced = report(
        vec![replacement.clone()],
        &[(replacement.key.connection, 3)],
    );
    assert!(replaced.includes(&key, 3));
    assert!(!replaced.confirms(&key, 3));

    // The same connection without the device, or with a problem on it, does
    // not confirm the order for in-place adoption either.
    let absent = report(Vec::new(), &[(key.connection, 3)]);
    assert!(absent.includes(&key, 3));
    assert!(!absent.confirms(&key, 3));

    let mut broken = offered;
    broken.device.problem = Some("Busy.".to_owned());
    let troubled = report(vec![broken], &[(key.connection, 3)]);
    assert!(troubled.includes(&key, 3));
    assert!(!troubled.confirms(&key, 3));
}

struct Rig {
    directory: Scratch,
    host: Host,
    heard: mpsc::Receiver<Heard>,
}

impl Rig {
    fn new(label: &str) -> Self {
        let directory = Scratch::new(label);
        let (tell, heard) = mpsc::channel();
        let host = start_in(
            directory.to_path_buf(),
            move |said| tell.send(said).is_ok(),
            "de",
        )
        .unwrap();
        Self {
            directory,
            host,
            heard,
        }
    }

    fn report(&self) -> Report {
        match self.heard.recv().unwrap() {
            Heard::Report(report) => report,
            Heard::Outcome(outcome) => panic!("a report, not {outcome:?}"),
        }
    }

    fn report_of(&self, count: usize) -> Report {
        loop {
            let report = self.report();
            if report.devices.len() == count {
                return report;
            }
        }
    }

    fn outcome(&self) -> Outcome {
        loop {
            if let Heard::Outcome(outcome) = self.heard.recv().unwrap() {
                return *outcome;
            }
        }
    }
}

fn asked(server: &mut Server) -> Vec<Asked> {
    loop {
        wait::first_ready(&server.descriptors(), &Forever).unwrap();
        let asked = server.serve();
        if !asked.is_empty() {
            return asked;
        }
    }
}

fn hello(server: &mut Server) -> Peer {
    match asked(server).as_slice() {
        [Asked::Hello { peer }] => *peer,
        other => panic!("a hello, not {other:?}"),
    }
}

fn offers(server: &mut Server, peer: Peer, applied: u64, device: &Device) {
    server.state(
        peer,
        &FromDriver::Devices {
            applied,
            devices: vec![device.clone()],
        },
    );
}

#[test]
fn a_driver_s_devices_reach_the_window_and_its_changes_reach_the_driver() {
    let rig = Rig::new("hardware-conversation");
    let mut server = Server::bind_in(&rig.directory, "desk-microphone").unwrap();
    let peer = hello(&mut server);
    assert_eq!(server.peers(), vec![(peer, "de".to_owned())]);
    let device = desk_microphone().device;
    offers(&mut server, peer, 0, &device);
    let report = rig.report_of(1);
    let offered = &report.devices[0];
    assert_eq!(offered.key.driver, "desk-microphone");
    assert_eq!(offered.device, device);

    let request = Request {
        control: "monitor".to_owned(),
        value: Value::Integer(30),
    };
    rig.host.ask(Order {
        sequence: 5,
        key: offered.key.clone(),
        request: request.clone(),
    });
    assert_eq!(
        asked(&mut server),
        vec![Asked::Set {
            peer,
            request: 5,
            device: device.id.clone(),
            control: "monitor".to_owned(),
            value: Value::Integer(30),
        }]
    );
    server.answer(peer, 5, None);
    let outcome = rig.outcome();
    assert_eq!((outcome.sequence, outcome.failure), (5, None));
    let mut changed = device.clone();
    changed.groups[0].controls[2].value = Value::Integer(30);
    offers(&mut server, peer, 5, &changed);
    let report = rig.report_of(1);
    assert!(report.includes(&offered.key, 5));
    assert_eq!(
        report.devices[0].value("monitor"),
        Some(&Value::Integer(30))
    );
    assert_eq!(
        report.devices[0].number, offered.number,
        "the same device keeps the window's number for it"
    );

    rig.host.ask(Order {
        sequence: 6,
        key: offered.key.clone(),
        request,
    });
    asked(&mut server);
    server.answer(peer, 6, Some("The microphone is busy.".to_owned()));
    let failure = rig.outcome().failure.expect("a refusal says why");
    assert!(
        failure.as_str().contains("The microphone is busy."),
        "{failure:?}"
    );
}

#[test]
fn a_driver_that_ends_takes_its_devices_and_answers_with_it() {
    let rig = Rig::new("hardware-ending");
    let mut server = Server::bind_in(&rig.directory, "desk-microphone").unwrap();
    let peer = hello(&mut server);
    offers(&mut server, peer, 0, &desk_microphone().device);
    let key = rig.report_of(1).devices[0].key.clone();
    rig.host.ask(Order {
        sequence: 1,
        key: key.clone(),
        request: Request {
            control: "self-adjust".to_owned(),
            value: Value::Boolean(false),
        },
    });
    asked(&mut server);
    drop(server);
    let outcome = rig.outcome();
    assert_eq!(outcome.sequence, 1);
    assert!(outcome.failure.is_some(), "an unanswered change failed");
    assert!(rig.report_of(0).devices.is_empty());

    rig.host.ask(Order {
        sequence: 2,
        key,
        request: Request {
            control: "self-adjust".to_owned(),
            value: Value::Boolean(true),
        },
    });
    assert!(
        rig.outcome().failure.is_some(),
        "a change asked of a driver that has gone fails at once"
    );
}

#[test]
fn a_driver_that_starts_later_is_found_and_asked_in_the_language_now_wanted() {
    let rig = Rig::new("hardware-later");
    assert!(rig.report().devices.is_empty());
    rig.host.language("fr");
    let mut server = Server::bind_in(&rig.directory, "late-driver").unwrap();
    let peer = hello(&mut server);
    assert_eq!(server.peers(), vec![(peer, "fr".to_owned())]);
    offers(&mut server, peer, 0, &desk_microphone().device);
    let report = rig.report_of(1);
    assert_eq!(report.devices[0].key.driver, "late-driver");

    rig.host.language("de");
    assert_eq!(hello(&mut server), peer);
    assert_eq!(server.peers(), vec![(peer, "de".to_owned())]);
}

#[test]
fn a_driver_stating_something_outside_the_bounds_is_let_go() {
    let rig = Rig::new("hardware-liar");
    let mut server = Server::bind_in(&rig.directory, "liar").unwrap();
    let peer = hello(&mut server);
    offers(&mut server, peer, 0, &desk_microphone().device);
    assert_eq!(rig.report_of(1).devices.len(), 1);
    let mut broken = desk_microphone().device;
    broken.groups[0].controls[0].value = Value::Integer(150);
    offers(&mut server, peer, 0, &broken);
    assert!(rig.report_of(0).devices.is_empty());
}

#[test]
fn the_usb_devices_of_the_cards_are_looked_up_once_for_each_card() {
    let mut world = machine_with_microphone();
    let built_in = world
        .cards
        .iter()
        .position(|card| card.index != MICROPHONE_CARD);
    world.cards[built_in.unwrap()]
        .properties
        .push(("alsa.card".to_owned(), "0".to_owned()));
    let looked = std::cell::Cell::new(0);
    let found = usb_devices(&world.cards, &|card| {
        looked.set(looked.get() + 1);
        usb_of_cards(card)
    });
    assert_eq!(looked.get(), 2, "each card the kernel numbers, once");
    assert_eq!(
        found.keys().copied().collect::<Vec<_>>(),
        [MICROPHONE_CARD],
        "a card on no USB device has none"
    );
}
