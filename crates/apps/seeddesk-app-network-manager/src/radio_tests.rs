//! Deterministic provider readbacks; no radios, system bus, or sleeps.
use super::{nm, radio::*, radio_client};
use crate::test_harness::{object, objects, props};
use seeddesk_app_services::dbus::{Message, Value};

fn radio(index: usize, kind: Kind, on: bool) -> Radio {
    Radio {
        identity: Identity {
            owner: ":1.42".into(),
            kind,
            path: format!("/radio/{index}"),
            devices: vec![(format!("/device/{index}"), format!("identity-{index}"))],
        },
        enabled: Some(on),
        hardware_enabled: Some(true),
    }
}
struct Fake {
    state: Snapshot,
    writes: Vec<(Identity, bool)>,
    refuse: Option<Kind>,
    pending: bool,
    cancel_after_write: Option<Cancellation>,
}
impl Provider for Fake {
    fn snapshot(&mut self) -> Snapshot {
        self.state.clone()
    }
    fn set(&mut self, id: &Identity, on: bool) -> Result<(), Failure> {
        self.writes.push((id.clone(), on));
        if self.refuse == Some(id.kind) {
            return Err(Failure::Refused);
        }
        if !self.pending {
            self.state
                .radios
                .iter_mut()
                .find(|r| &r.identity == id)
                .unwrap()
                .enabled = Some(on);
        }
        if let Some(cancel) = &self.cancel_after_write {
            cancel.cancel();
        }
        Ok(())
    }
}
fn fake(radios: Vec<Radio>) -> Fake {
    Fake {
        state: Snapshot {
            radios,
            issues: vec![],
        },
        writes: vec![],
        refuse: None,
        pending: false,
        cancel_after_write: None,
    }
}
fn disable(provider: &mut Fake) -> Report {
    let selected = provider.state.clone();
    let Outcome::Applied(report) = perform(
        provider,
        &Action::Disable {
            selected,
            cancel: Cancellation::default(),
        },
    ) else {
        panic!("write receipt")
    };
    report
}

#[test]
fn radio_shutdown_restores_only_previously_on_exact_radios() {
    let mut provider = fake(vec![
        radio(1, Kind::Wifi, true),
        radio(2, Kind::Wwan, false),
        radio(3, Kind::Bluetooth, true),
    ]);
    let report = disable(&mut provider);
    assert_eq!(report.completion(), Completion::Complete);
    assert_eq!(report.readback.state(), State::Off);
    assert_eq!(provider.writes.len(), 2);
    let saved = report.restore.unwrap();
    assert_eq!(saved.radios.len(), 2);
    provider.state.radios.push(radio(4, Kind::Bluetooth, false));
    let Outcome::Applied(restored) = perform(
        &mut provider,
        &Action::Restore {
            saved,
            cancel: Cancellation::default(),
        },
    ) else {
        panic!("restore receipt")
    };
    assert_eq!(restored.completion(), Completion::Complete);
    assert_eq!(
        provider
            .state
            .radios
            .iter()
            .map(|r| r.enabled)
            .collect::<Vec<_>>(),
        vec![Some(true), Some(false), Some(true), Some(false)]
    );
}

#[test]
fn radio_refusal_unknown_block_and_pending_are_not_claimed_as_success() {
    let mut provider = fake(vec![
        radio(1, Kind::Wifi, true),
        radio(2, Kind::Bluetooth, true),
    ]);
    provider.refuse = Some(Kind::Bluetooth);
    let report = disable(&mut provider);
    assert_eq!(report.completion(), Completion::Partial);
    assert_eq!(report.results[0].after, Some(false));
    assert_eq!(
        report.results[1].result,
        ResultState::Failed(Failure::Refused)
    );
    assert_eq!(report.results[1].after, Some(true));
    provider.refuse = None;
    provider.pending = true;
    assert_eq!(disable(&mut provider).completion(), Completion::Pending);
    provider.state.radios[1].enabled = None;
    assert_eq!(
        disable(&mut provider).results[1].result,
        ResultState::Failed(Failure::Unknown)
    );
    provider.state.radios[0].hardware_enabled = Some(false);
    provider.state.radios[0].enabled = Some(false);
    let saved = Restore {
        radios: vec![provider.state.radios[0].identity.clone()],
    };
    let Outcome::Applied(report) = perform(
        &mut provider,
        &Action::Restore {
            saved,
            cancel: Cancellation::default(),
        },
    ) else {
        panic!("restore")
    };
    assert_eq!(
        report.results[0].result,
        ResultState::Failed(Failure::Blocked)
    );
}

#[test]
fn replacement_owners_and_aggregate_members_never_receive_the_old_action() {
    for change in 0..2 {
        let mut provider = fake(vec![radio(1, Kind::Wifi, true)]);
        let selected = provider.state.clone();
        if change == 0 {
            provider.state.radios[0].identity.owner = ":1.43".into();
        } else {
            provider.state.radios[0]
                .identity
                .devices
                .push(("/new".into(), "new identity".into()));
        }
        let Outcome::Applied(report) = perform(
            &mut provider,
            &Action::Disable {
                selected,
                cancel: Cancellation::default(),
            },
        ) else {
            panic!("receipt")
        };
        assert_eq!(
            report.results[0].result,
            ResultState::Failed(Failure::Changed)
        );
        assert!(provider.writes.is_empty());
    }
}

#[test]
fn cancellation_stops_later_writes_and_keeps_the_partial_restore_receipt() {
    let mut provider = fake(vec![
        radio(1, Kind::Wifi, true),
        radio(2, Kind::Bluetooth, true),
    ]);
    let cancel = Cancellation::default();
    provider.cancel_after_write = Some(cancel.clone());
    let selected = provider.state.clone();
    let Outcome::Applied(report) = perform(&mut provider, &Action::Disable { selected, cancel })
    else {
        panic!("receipt")
    };
    assert_eq!(report.completion(), Completion::Cancelled);
    assert_eq!(provider.writes.len(), 1);
    assert_eq!(report.restore.unwrap().radios.len(), 1);
    assert_eq!(
        report.results[1].result,
        ResultState::Failed(Failure::Cancelled)
    );
}

#[test]
fn every_selected_radio_is_handled_without_a_fixed_count_cap() {
    let mut provider = fake((0..137).map(|n| radio(n, Kind::Bluetooth, true)).collect());
    assert_eq!(disable(&mut provider).completion(), Completion::Complete);
    assert_eq!(provider.writes.len(), 137);
}

#[test]
fn real_radio_messages_leave_wired_networking_enabled_and_never_use_enable_or_sleep() {
    let mut wifi = true;
    let mut wwan = true;
    let mut bluetooth = true;
    let mut writes = vec![];
    {
        let mut bus = radio_client::Bus(|request: Message| {
            let mut reply = Message::reply_to(&request);
            match request.member.as_deref().unwrap() {
                "GetNameOwner" => reply.body.push(Value::Str(
                    if request.body[0].as_str() == Some(nm::SERVICE) {
                        ":1.10"
                    } else {
                        ":1.11"
                    }
                    .into(),
                )),
                "GetManagedObjects" => {
                    let items = if request.destination.as_deref() == Some(":1.10") {
                        vec![
                            object(
                                nm::MANAGER_PATH,
                                &[(
                                    nm::MANAGER_INTERFACE,
                                    props(&[
                                        ("NetworkingEnabled", Value::Bool(true)),
                                        ("WirelessEnabled", Value::Bool(wifi)),
                                        ("WirelessHardwareEnabled", Value::Bool(true)),
                                        ("WwanEnabled", Value::Bool(wwan)),
                                        ("WwanHardwareEnabled", Value::Bool(true)),
                                    ]),
                                )],
                            ),
                            object(
                                "/wifi",
                                &[(
                                    nm::DEVICE_INTERFACE,
                                    props(&[
                                        ("DeviceType", Value::U32(2)),
                                        ("Udi", Value::Str("wifi-udi".into())),
                                    ]),
                                )],
                            ),
                            object(
                                "/wwan",
                                &[(
                                    nm::DEVICE_INTERFACE,
                                    props(&[
                                        ("DeviceType", Value::U32(8)),
                                        ("Udi", Value::Str("wwan-udi".into())),
                                    ]),
                                )],
                            ),
                            object(
                                "/wired",
                                &[(
                                    nm::DEVICE_INTERFACE,
                                    props(&[
                                        ("DeviceType", Value::U32(1)),
                                        ("State", Value::U32(100)),
                                    ]),
                                )],
                            ),
                        ]
                    } else {
                        vec![object(
                            "/org/bluez/hci0",
                            &[(
                                "org.bluez.Adapter1",
                                props(&[
                                    ("Address", Value::Str("00:11:22:33:44:55".into())),
                                    ("Powered", Value::Bool(bluetooth)),
                                ]),
                            )],
                        )]
                    };
                    reply.body.push(objects(items));
                }
                "Set" => {
                    let property = request.body[1].as_str().unwrap();
                    let value = request.body[2].as_bool().unwrap();
                    match property {
                        "WirelessEnabled" => wifi = value,
                        "WwanEnabled" => wwan = value,
                        "Powered" => bluetooth = value,
                        other => panic!("unexpected write: {other}"),
                    }
                    writes.push((request.destination.clone().unwrap(), property.to_owned()));
                }
                other => panic!("radio action must never call {other}"),
            }
            Ok(reply)
        });
        let selected = bus.snapshot();
        assert_eq!(selected.radios.len(), 3, "wired device has no radio action");
        let Outcome::Applied(report) = perform(
            &mut bus,
            &Action::Disable {
                selected,
                cancel: Cancellation::default(),
            },
        ) else {
            panic!("receipt")
        };
        assert_eq!(report.completion(), Completion::Complete);
        assert_eq!(report.readback.state(), State::Off);
    }
    assert!(!wifi && !wwan && !bluetooth);
    assert_eq!(writes.len(), 3);
    assert!(writes.iter().all(|(owner, _)| owner.starts_with(':')));
}

#[test]
fn conversation_ignores_stale_receipts_and_keeps_cancelled_partial_results() {
    let mut conversation = Conversation::default();
    conversation.snapshot = Some(fake(vec![radio(1, Kind::Wifi, true)]).state);
    let action = conversation.disable().unwrap();
    assert!(conversation.begin(7, action));
    assert!(!conversation.finish(6, Outcome::Read(Snapshot::default())));
    conversation.cancel();
    let mut provider = fake(vec![radio(1, Kind::Wifi, true)]);
    let outcome = perform(&mut provider, &conversation.pending.as_ref().unwrap().1);
    assert!(conversation.finish(7, outcome));
    assert_eq!(
        conversation.report.as_ref().unwrap().completion(),
        Completion::Cancelled
    );
    assert_eq!(fake(vec![]).state.state(), State::NoRadios);
}

fn run(conversation: &mut Conversation, provider: &mut Fake, sequence: u64, action: Action) {
    assert!(conversation.begin(sequence, action.clone()));
    assert!(conversation.finish(sequence, perform(provider, &action)));
}

#[test]
fn restoring_an_empty_receipt_finishes_the_transaction() {
    let mut provider = fake(vec![radio(1, Kind::Wifi, false)]);
    let mut conversation = Conversation::default();
    conversation.snapshot = Some(provider.snapshot());
    let action = conversation.disable().unwrap();
    run(&mut conversation, &mut provider, 1, action);
    assert!(conversation.restore.as_ref().unwrap().radios.is_empty());
    let action = conversation.on_action().unwrap();
    assert!(matches!(action, Action::Restore { .. }));
    run(&mut conversation, &mut provider, 2, action);
    assert_eq!(
        conversation.report.as_ref().unwrap().completion(),
        Completion::Empty
    );
    assert!(conversation.restore.is_none());
    assert!(conversation.disable().is_some());
    assert!(
        provider.writes.is_empty(),
        "a previously-off radio stays off"
    );
}

#[test]
fn stale_restore_ids_do_not_block_new_radio_shutdown_or_explicit_enable_current() {
    let mut provider = fake(vec![radio(1, Kind::Wifi, true)]);
    let mut conversation = Conversation::default();
    conversation.snapshot = Some(provider.snapshot());
    let action = conversation.disable().unwrap();
    run(&mut conversation, &mut provider, 1, action);
    provider.state.radios = vec![radio(2, Kind::Bluetooth, true)];
    let action = conversation.restore_action().unwrap();
    run(&mut conversation, &mut provider, 2, action);
    assert_eq!(
        conversation.report.as_ref().unwrap().completion(),
        Completion::Failed
    );
    let action = conversation.disable().unwrap();
    run(&mut conversation, &mut provider, 3, action);
    assert_eq!(provider.state.radios[0].enabled, Some(false));
    assert_eq!(conversation.restore.as_ref().unwrap().radios.len(), 2);
    let action = conversation.enable_current_action().unwrap();
    run(&mut conversation, &mut provider, 4, action);
    assert_eq!(provider.state.radios[0].enabled, Some(true));
    assert!(conversation.restore.is_none());
    assert!(provider.writes.iter().all(|(id, _)| id.owner == ":1.42"));
}

#[test]
fn reopening_without_a_receipt_offers_explicit_current_radio_enablement() {
    let mut provider = fake(vec![
        radio(1, Kind::Wifi, false),
        radio(2, Kind::Wwan, false),
    ]);
    let mut conversation = Conversation::default();
    run(&mut conversation, &mut provider, 1, Action::Read);
    assert!(provider.writes.is_empty(), "opening changes nothing");
    let action = conversation.on_action().unwrap();
    assert!(matches!(action, Action::Enable { .. }));
    run(&mut conversation, &mut provider, 2, action);
    assert_eq!(provider.writes.len(), 2);
    assert!(provider
        .state
        .radios
        .iter()
        .all(|radio| radio.enabled == Some(true)));
}
