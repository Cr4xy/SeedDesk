use seeddesk_app_services::dbus::{Message, Value, MESSAGE_TYPE_SIGNAL};

use super::fwupd::{self, Service};
use super::model::{flags, Device, Failure, LastResult, Operation, Progress, Release, Step};
use super::provider;

fn dictionary(entries: Vec<(&str, Value)>) -> Value {
    Value::Array {
        element: "{sv}".to_owned(),
        items: entries
            .into_iter()
            .map(|(key, value)| {
                Value::DictEntry(
                    Box::new(Value::Str(key.to_owned())),
                    Box::new(Value::Variant(Box::new(value))),
                )
            })
            .collect(),
    }
}

fn strings(items: &[&str]) -> Value {
    Value::Array {
        element: "s".to_owned(),
        items: items
            .iter()
            .map(|item| Value::Str((*item).to_owned()))
            .collect(),
    }
}

fn dock(update: Option<Release>) -> Device {
    Device {
        id: "1a2b".to_owned(),
        name: "Thunderbolt dock".to_owned(),
        vendor: Some("Dock maker".to_owned()),
        version: Some("1.0".to_owned()),
        flags: flags::UPDATABLE,
        update,
        last: None,
    }
}

fn offer(version: &str) -> Release {
    Release {
        version: version.to_owned(),
        notes: Some("Fixes charging".to_owned()),
        size: Some(18),
    }
}

#[derive(Default)]
struct Fake {
    devices: Vec<Device>,
    releases: Vec<Release>,
    clients: Vec<Vec<String>>,
    client_failure: Option<Failure>,
}

impl Service for Fake {
    fn devices(&mut self) -> Result<Vec<Device>, Failure> {
        Ok(self.devices.clone())
    }
    fn upgrades(&mut self, _device: &str) -> Result<Vec<Release>, Failure> {
        Ok(self.releases.clone())
    }
    fn last_result(&mut self, _device: &str) -> Result<Option<LastResult>, Failure> {
        Ok(None)
    }
    fn client(
        &mut self,
        arguments: &[&str],
        progress: &mut dyn FnMut(Progress),
    ) -> Result<(), Failure> {
        self.clients.push(
            arguments
                .iter()
                .map(|argument| (*argument).to_owned())
                .collect(),
        );
        if let Some(failure) = self.client_failure.clone() {
            return Err(failure);
        }
        progress(Progress {
            step: Some(Step::Status(5)),
            percentage: Some(40),
            request: None,
        });
        if arguments.first() == Some(&"update") {
            self.releases.clear();
        }
        Ok(())
    }
}

#[test]
fn fwupds_dictionaries_read_as_devices_releases_and_results() {
    let record = dictionary(vec![
        ("DeviceId", Value::Str("1a2b".into())),
        ("Name", Value::Str("Thunderbolt dock".into())),
        ("Vendor", Value::Str("Dock maker".into())),
        ("Version", Value::Str("1.0".into())),
        ("Flags", Value::U64(flags::UPDATABLE | flags::NEEDS_REBOOT)),
    ]);
    let device = fwupd::device(&record).expect("a device");
    assert_eq!(device.name, "Thunderbolt dock");
    assert!(fwupd::updatable(&device));
    assert!(device.needs_restart());

    let hidden = Device {
        flags: flags::UPDATABLE | flags::UPDATABLE_HIDDEN,
        ..device.clone()
    };
    assert!(!fwupd::updatable(&hidden), "fwupd hides this one itself");

    let release = fwupd::release(&dictionary(vec![
        ("Version", Value::Str("1.1".into())),
        (
            "Description",
            Value::Str("<p>Fixes charging.</p><ul><li>Faster</li></ul>".into()),
        ),
        ("Size", Value::U64(18)),
        (
            "Locations",
            strings(&["https://fwupd.org/downloads/dock.cab"]),
        ),
    ]))
    .expect("a release");
    assert_eq!(release.version, "1.1");
    assert_eq!(release.size, Some(18));
    let notes = release.notes.expect("readable notes");
    assert!(
        notes.contains("Fixes charging.") && notes.contains("Faster") && !notes.contains('<'),
        "{notes}"
    );

    for (state, expected) in [
        (2, Some(LastResult::Succeeded)),
        (3, Some(LastResult::Failed(Some("no power".into())))),
        (4, Some(LastResult::NeedsRestart)),
        (1, None),
    ] {
        let record = dictionary(vec![
            ("UpdateState", Value::U32(state)),
            ("UpdateError", Value::Str("no power".into())),
        ]);
        assert_eq!(fwupd::last_result(&record), expected, "state {state}");
    }
}

#[test]
fn fwupds_progress_and_requests_are_read_from_its_signals() {
    let mut changed = Message::call(
        "",
        "/",
        "org.freedesktop.DBus.Properties",
        "PropertiesChanged",
        vec![
            Value::Str("org.freedesktop.fwupd".into()),
            dictionary(vec![
                ("Status", Value::U32(5)),
                ("Percentage", Value::U32(130)),
            ]),
            strings(&[]),
        ],
    );
    changed.kind = MESSAGE_TYPE_SIGNAL;
    let mut progress = Progress::default();
    assert!(fwupd::progress_change(&changed, &mut progress));
    assert_eq!(progress.step, Some(Step::Status(5)));
    assert_eq!(progress.percentage, Some(100), "a percentage stays one");

    let mut asked = Message::call(
        "",
        "/",
        "org.freedesktop.fwupd",
        "DeviceRequest",
        vec![dictionary(vec![(
            "UpdateMessage",
            Value::Str("Unplug the dock and plug it in again.".into()),
        )])],
    );
    asked.kind = MESSAGE_TYPE_SIGNAL;
    assert_eq!(
        fwupd::request(&asked).as_deref(),
        Some("Unplug the dock and plug it in again.")
    );
}

#[test]
fn a_failed_client_is_explained_by_its_own_last_words() {
    assert_eq!(
        fwupd::explanation(
            "Downloading…\nFailed to download: no network\n",
            "",
            Some(1)
        ),
        "Failed to download: no network"
    );
    assert_eq!(
        fwupd::explanation("", "{\n}\n", Some(1)),
        "fwupdmgr ended with status 1",
        "JSON punctuation is not an explanation"
    );
}

#[test]
fn reading_runs_no_client_and_lists_only_updatable_devices() {
    let mut service = Fake {
        devices: vec![
            dock(None),
            Device {
                id: "cpu".into(),
                name: "Processor".into(),
                flags: 0,
                ..dock(None)
            },
        ],
        releases: vec![offer("1.1")],
        ..Fake::default()
    };
    let snapshot = provider::run(&Operation::Read, &mut service, &mut |_| {}).unwrap();
    assert!(service.clients.is_empty(), "reading downloads nothing");
    assert_eq!(snapshot.devices.len(), 1);
    assert_eq!(
        snapshot.devices[0]
            .update
            .as_ref()
            .map(|r| r.version.as_str()),
        Some("1.1")
    );
}

#[test]
fn checking_has_fwupd_refresh_its_catalogue_and_reads_again() {
    let mut service = Fake {
        devices: vec![dock(None)],
        ..Fake::default()
    };
    let snapshot = provider::run(&Operation::Check, &mut service, &mut |_| {}).unwrap();
    assert_eq!(service.clients, vec![vec!["refresh", "--force"]]);
    assert_eq!(snapshot.devices.len(), 1);
}

#[test]
fn an_update_runs_only_for_the_release_it_was_pressed_for() {
    let update = Operation::Update {
        device: "1a2b".into(),
        version: "1.1".into(),
    };
    let mut service = Fake {
        devices: vec![dock(None)],
        releases: vec![offer("1.1")],
        ..Fake::default()
    };
    let mut seen = Vec::new();
    let snapshot = provider::run(&update, &mut service, &mut |progress| {
        seen.push(progress.step)
    })
    .unwrap();
    assert_eq!(service.clients, vec![vec!["update", "1a2b"]]);
    assert_eq!(
        seen,
        vec![Some(Step::Status(5))],
        "the page hears fwupd's steps"
    );
    assert!(
        snapshot.devices[0].update.is_none(),
        "read again afterwards"
    );

    // A newer catalogue offers another version than the press was made on.
    let mut service = Fake {
        devices: vec![dock(None)],
        releases: vec![offer("1.2")],
        ..Fake::default()
    };
    assert_eq!(
        provider::run(&update, &mut service, &mut |_| {}),
        Err(Failure::Changed)
    );
    assert!(service.clients.is_empty(), "nothing is installed");

    let mut service = Fake {
        devices: vec![dock(None)],
        releases: vec![offer("1.1")],
        client_failure: Some(Failure::Refused("The battery is too low".into())),
        ..Fake::default()
    };
    assert_eq!(
        provider::run(&update, &mut service, &mut |_| {}),
        Err(Failure::Refused("The battery is too low".into()))
    );
}

mod page {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use seeddesk_control_ui::{Action, Model};

    use super::super::controller::{Controller, Job, Outcome};
    use super::super::model::{Operation, Snapshot};
    use super::{dock, offer};
    use crate::pages::firmware_form::Firmware;

    struct Done(Outcome);
    impl Job for Done {
        fn is_finished(&self) -> bool {
            true
        }
        fn join(self: Box<Self>) -> Outcome {
            self.0
        }
    }

    fn page(snapshot: Snapshot) -> (Firmware, Arc<Mutex<Vec<Operation>>>) {
        let started = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&started);
        let controller = Controller::with_start(Box::new(move |operation, _, _| {
            record.lock().unwrap().push(operation);
            Ok(Box::new(Done(Ok(snapshot.clone()))) as Box<dyn Job>)
        }));
        (Firmware::with_controller(controller), started)
    }

    fn settle(firmware: &mut Firmware) {
        firmware.refresh();
        assert_eq!(firmware.refresh_within(), None, "the worker has finished");
    }

    fn press(firmware: &mut Firmware, id: &str) {
        firmware.action(Action::Activate {
            id: id.to_owned(),
            fields: BTreeMap::new(),
        });
    }

    fn action_of(firmware: &Firmware, row: &str) -> String {
        firmware
            .view()
            .rows
            .iter()
            .find(|candidate| candidate.id == row)
            .and_then(|candidate| candidate.action_id.clone())
            .unwrap_or_else(|| panic!("no {row} row"))
    }

    #[test]
    fn showing_the_page_reads_once_and_an_update_names_the_release_shown() {
        let snapshot = Snapshot {
            devices: vec![dock(Some(offer("1.1")))],
        };
        let (mut firmware, started) = page(snapshot);
        settle(&mut firmware);
        settle(&mut firmware);
        assert_eq!(*started.lock().unwrap(), vec![Operation::Read]);
        let rows = firmware.view().rows;
        assert!(rows
            .iter()
            .any(|row| row.label.starts_with("Update available: 1.1 (")));
        // The devices stand under one group heading, each under its own
        // heading one level below it.
        let kind = |id: &str| {
            rows.iter()
                .find(|row| row.id == id)
                .unwrap_or_else(|| panic!("no {id} row"))
                .kind
                .clone()
        };
        assert_eq!(kind("devices"), seeddesk_control_ui::RowKind::GroupHeading);
        assert_eq!(kind("device:0:name"), seeddesk_control_ui::RowKind::Heading);

        let update = action_of(&firmware, "device:0:update");
        press(&mut firmware, &update);
        settle(&mut firmware);
        assert_eq!(
            started.lock().unwrap().last(),
            Some(&Operation::Update {
                device: "1a2b".into(),
                version: "1.1".into(),
            })
        );

        // A press made on a list the page no longer shows does nothing.
        let before = started.lock().unwrap().len();
        press(&mut firmware, "update:0:999");
        settle(&mut firmware);
        assert_eq!(started.lock().unwrap().len(), before);

        press(&mut firmware, "check");
        settle(&mut firmware);
        assert_eq!(started.lock().unwrap().last(), Some(&Operation::Check));
    }
}
