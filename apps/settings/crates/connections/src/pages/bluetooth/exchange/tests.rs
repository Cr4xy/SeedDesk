use super::*;
#[allow(unused_imports)]
use crate::pages::bluetooth::model::{
    DevicePresentation as _, KindPresentation as _, SnapshotPresentation as _,
    StatePresentation as _,
};
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_services::obex_protocol::{self as p, recovered as r};
use seeddesk_settings_ui::test_support::{rect_centre as centre, with_language, Frame, PLAIN};

fn id(serial: u64) -> p::RequestId {
    p::RequestId { owner: 501, serial }
}
fn provider() -> p::ProviderId {
    p::ProviderId {
        bus_epoch: 4,
        unique_owner: ":1.42".into(),
    }
}
fn binding() -> crate::obex::ServiceBinding {
    crate::obex::ServiceBinding {
        bus_id: "a".repeat(32),
        owner: ":1.42".into(),
    }
}
fn device() -> p::DeviceId {
    p::DeviceId {
        bluez: provider(),
        adapter_path: "/org/bluez/hci0".into(),
        device_path: "/org/bluez/hci0/dev_11_22_33_44_55_66".into(),
        address: "11:22:33:44:55:66".into(),
    }
}
fn directory() -> p::DirectoryId {
    p::DirectoryId {
        lease: 7,
        device: 2,
        inode: 3,
    }
}
fn consent() -> p::ReceiveConsent {
    p::ReceiveConsent {
        id: id(2),
        provider: provider(),
        directory: directory(),
    }
}
fn identity(serial: u64) -> p::TransferId {
    p::TransferId {
        request: id(serial),
        provider: provider(),
        device: device(),
        session_path: "/session/1".into(),
        transfer_path: "/session/1/file/1".into(),
        incarnation: serial,
    }
}
fn offer(serial: u64) -> p::IncomingOffer {
    p::IncomingOffer {
        transfer: identity(serial),
        authorization_serial: 100 + serial as u32,
        consent: consent().id,
        remote_name: "notes.txt".into(),
        size: Some(8192),
    }
}
fn stage() -> p::StageId {
    p::StageId {
        lease: 11,
        device: 2,
        inode: 12,
        bytes: 0,
    }
}
fn destination() -> p::Destination {
    p::Destination {
        directory: directory(),
        name: "approved.txt".into(),
    }
}
fn received() -> p::ReceivedData {
    p::ReceivedData {
        stage: stage(),
        completeness: p::Completeness::Unconfirmed {
            reason: "native close cannot prove completion".into(),
        },
    }
}
fn transfer(phase: p::Phase) -> p::Transfer {
    p::Transfer {
        request: id(3),
        provider: provider(),
        device: device(),
        identity: Some(identity(3)),
        file: p::File::Receive {
            offer: Box::new(offer(3)),
            destination: Some(destination()),
        },
        progress: p::Progress {
            transferred: 0,
            total: None,
        },
        receive_size_conflict: false,
        exceeded_announced_size: false,
        received: if matches!(
            phase,
            p::Phase::AwaitingApproval | p::Phase::Starting | p::Phase::Transferring
        ) {
            None
        } else {
            Some(received())
        },
        stop_requested: true,
        phase,
    }
}
fn view() -> crate::obex::View {
    crate::obex::View {
        snapshot: p::Snapshot::default(),
        pending: Vec::new(),
        pending_receive: Vec::new(),
        pending_recovery: Vec::new(),
        recovery_unavailable: None,
        notice: None,
        send_unavailable: None,
        receive_unavailable: None,
        actor_cleanup: None,
        actor_cleanup_request: None,
        receive_cleanup_requests: Vec::new(),
    }
}
fn panel(rows: Vec<Row>) -> Panel {
    let mut panel = Panel::new(super::super::fixture::text());
    panel.resized(540, 760);
    panel.update(rows);
    panel
}
fn english<R>(body: impl FnOnce() -> R) -> R {
    crate::service_locale::in_language(seeddesk_locale::Language::English, body)
}
fn button_row(serial: u64) -> Row {
    let mut row = Row::new(Key::Transfer(id(serial)), format!("File {serial}"));
    row.button(
        "Stop",
        Action::Request(p::Request::Stop {
            transfer: identity(serial),
        }),
        Availability::disabled(),
    );
    row
}
#[track_caller]
fn approve_target(panel: &Panel) -> Target {
    panel
        .shown
        .iter()
        .flat_map(|row| {
            row.buttons
                .iter()
                .map(|button| Target::Button(row.key, Box::new(button.action.clone())))
        })
        .find(|target| matches!(target, Target::Button(_, action) if matches!(action.as_ref(), Action::Approve { .. })))
        .expect("the offer can be approved")
}

#[test]
fn closed_admission_blocks_new_approvals_but_keeps_owned_data_and_exact_cleanup_actions() {
    english(|| {
        let mut v = view();
        v.snapshot.receive = Some(consent());
        v.snapshot.receive_ready = true;
        v.snapshot.transfers = vec![transfer(p::Phase::AwaitingApproval), {
            let mut t = transfer(p::Phase::Retained {
                reason: p::RetainedReason::Stopped,
            });
            t.request = id(4);
            t.identity = Some(identity(4));
            if let p::File::Receive { offer, .. } = &mut t.file {
                **offer = self::offer(4);
            }
            t
        }];
        v.actor_cleanup = Some("still owned".into());
        v.actor_cleanup_request = Some(id(1));
        let rows = presentation::rows(&v, Availability::disabled());
        let buttons: Vec<_> = rows.iter().flat_map(|r| &r.buttons).collect();
        assert!(buttons
            .iter()
            .any(|b| matches!(b.action, Action::Approve { .. }) && !b.enabled));
        assert!(buttons
            .iter()
            .any(|b| matches!(b.action, Action::Request(p::Request::Refuse { .. })) && b.enabled));
        assert!(buttons
            .iter()
            .any(|b| matches!(b.action, Action::Save { .. }) && b.enabled));
        assert!(buttons.iter().any(|b| matches!(
            b.action,
            Action::Request(p::Request::KeepReceivedData { .. })
        ) && b.enabled));
        assert!(buttons.iter().any(|b| matches!(
            b.action,
            Action::Request(p::Request::DiscardReceivedData { .. })
        ) && b.enabled));
        assert!(buttons.iter().any(|b| b.action
            == Action::Request(p::Request::RetryCleanup { request: id(1) })
            && b.enabled));
        assert!(!Availability::disabled().permits_new());
        assert!(Availability::synthetic().permits_new());
    });
}

#[test]
fn disabled_admission_returns_before_opening_any_file_question_or_worker() {
    use std::cell::Cell;
    let called = Cell::new(false);
    let mut chooser = Chooser::default();
    let result = chooser.begin(
        Action::Send {
            device: device(),
            binding: binding(),
        },
        None,
        Availability::disabled(),
        |_| {
            called.set(true);
            panic!("disabled UI must never ask the chooser");
        },
    );
    assert!(result.is_err());
    assert!(!called.get());
    assert!(!chooser.waiting());
    assert!(chooser.wait().is_none());
}

#[test]
fn all_new_native_actions_refuse_before_the_real_controller_can_admit_them() {
    let workers = seeddesk_app_storage::owned_work::RunWorkers::default();
    let mut controller =
        crate::obex::Controller::new(crate::obex::next_owner().unwrap(), workers.clone()).unwrap();
    let mut chooser = Chooser::default();
    for action in [
        Action::Scan,
        Action::Receive {
            bluez: provider(),
            binding: binding(),
        },
        Action::Send {
            device: device(),
            binding: binding(),
        },
        Action::Approve {
            offer: offer(3),
            directory: directory(),
        },
        Action::SaveRecovered(r::Id {
            scan: id(8),
            serial: 1,
        }),
        Action::DiscardRecovered(r::Id {
            scan: id(8),
            serial: 1,
        }),
    ] {
        assert!(chooser
            .act(
                Intent {
                    action,
                    name: Some("approved.txt".into())
                },
                &mut controller,
                Availability::disabled()
            )
            .is_err());
        assert!(!controller.busy());
        assert!(!chooser.waiting());
        assert!(controller.snapshot().snapshot.transfers.is_empty());
        assert!(controller.snapshot().snapshot.recovered.scans.is_empty());
    }
    assert_eq!(workers.retained_for_test(), 0);
}

#[test]
fn a_late_owned_selection_is_not_submitted_after_its_exact_action_changes() {
    use seeddesk_app_services::file_question::{self, Question, SelectedFiles, SelectionKind};
    let scratch = seeddesk_app_storage::test_support::Directory::new("bluetooth-ui-late-selection");
    scratch.write("chosen.txt", b"held");
    let selected =
        SelectedFiles::capture(&[scratch.join("chosen.txt")], SelectionKind::File, 0).unwrap();
    let mut answer = Some(selected);
    let _answer =
        file_question::stand_in::answering_selected(move |_| Some(Ok(answer.take().unwrap())));
    let workers = seeddesk_app_storage::owned_work::RunWorkers::default();
    let mut controller =
        crate::obex::Controller::new(crate::obex::next_owner().unwrap(), workers.clone()).unwrap();
    let mut chooser = Chooser::default();
    chooser
        .begin(
            Action::Send {
                device: device(),
                binding: binding(),
            },
            None,
            Availability::synthetic(),
            Question::ask_selected,
        )
        .unwrap();
    assert!(chooser.poll(&mut controller, Availability::synthetic(), |_| false));
    assert!(!controller.busy());
    assert_eq!(workers.retained_for_test(), 0);
    assert!(!chooser.waiting());
    assert!(chooser.notice.is_some());
    seeddesk_app_storage::owned_work::finish_retirements_for_test();
}

#[test]
fn cancelling_a_folder_question_withdraws_its_late_answer_without_restoring_consent() {
    use seeddesk_app_services::file_question::{self, Answer, Question};
    let _answer = file_question::stand_in::answering(|_| None);
    let mut chooser = Chooser::default();
    chooser
        .begin(
            Action::Receive {
                bluez: provider(),
                binding: binding(),
            },
            None,
            Availability::synthetic(),
            Question::ask_selected,
        )
        .unwrap();
    assert!(chooser.waiting());
    chooser.cancel();
    assert!(!chooser.waiting());
    assert!(chooser.wait().is_none());
    assert!(!file_question::stand_in::answer_waiting(Answer::Cancelled));
}

#[test]
fn received_file_folder_questions_open_in_downloads() {
    use seeddesk_app_services::file_question::{self, Question};
    use seeddesk_app_storage::homes;
    let home = homes::home();
    let downloads = chooser::received_folder(&home, &homes::user_dirs_document(&home));
    for action in [
        Action::Receive {
            bluez: provider(),
            binding: binding(),
        },
        Action::SaveRecovered(r::Id {
            scan: id(8),
            serial: 1,
        }),
    ] {
        let opened = std::rc::Rc::new(std::cell::RefCell::new(None));
        let seen = std::rc::Rc::clone(&opened);
        let _answer = file_question::stand_in::answering(move |question| {
            *seen.borrow_mut() = question.folder().map(std::path::Path::to_owned);
            None
        });
        let mut chooser = Chooser::default();
        chooser
            .begin(
                action,
                Some("notes.txt".into()),
                Availability::synthetic(),
                Question::ask_selected,
            )
            .unwrap();
        chooser.cancel();
        assert_eq!(opened.borrow().as_ref(), Some(&downloads));
    }
}

#[test]
fn the_received_folder_is_downloads_where_this_machine_has_it_and_home_without() {
    let scratch = seeddesk_app_storage::test_support::Directory::new("bluetooth-received-folder");
    let home = scratch.join("home");
    std::fs::create_dir(&home).unwrap();
    let named = "XDG_DOWNLOAD_DIR=\"$HOME/Herunterladen\"\n";
    assert_eq!(chooser::received_folder(&home, named), home);
    assert_eq!(chooser::received_folder(&home, ""), home);
    for folder in ["Herunterladen", "Downloads"] {
        std::fs::create_dir(home.join(folder)).unwrap();
    }
    assert_eq!(
        chooser::received_folder(&home, named),
        home.join("Herunterladen")
    );
    assert_eq!(chooser::received_folder(&home, ""), home.join("Downloads"));
}

#[test]
fn inspection_chooser_is_deliberate_and_cancellable_while_transfers_stay_disabled() {
    use seeddesk_app_services::file_question::{self, Answer, Question};
    english(|| {
        let _answer = file_question::stand_in::answering(|_| None);
        let mut chooser = Chooser::default();
        assert!(!Availability::disabled().permits_new());
        assert!(!Action::CheckFileAccess.new_admission());
        let app = super::super::fixture::app();
        let mut pane = Panel::new(super::super::fixture::text());
        pane.synchronize(
            Ok(&view()),
            &app.snapshot,
            &app.snapshot,
            None,
            Availability::disabled(),
            &chooser,
        );
        assert!(pane.action_available(&Action::CheckFileAccess));
        assert!(pane
            .latest
            .iter()
            .flat_map(|row| &row.buttons)
            .all(|button| !button.enabled || !button.action.new_admission()));
        chooser
            .begin(
                Action::CheckFileAccess,
                None,
                Availability::disabled(),
                Question::ask_selected,
            )
            .unwrap();
        assert!(chooser.waiting());
        assert!(chooser
            .begin(
                Action::CheckFileAccess,
                None,
                Availability::disabled(),
                Question::ask_selected
            )
            .is_err());
        chooser.cancel();
        assert!(!file_question::stand_in::answer_waiting(Answer::Cancelled));
        assert!(!chooser.waiting());
    });
}

#[test]
fn inspection_chooser_forwards_the_real_file_and_receipt_after_path_replacement() {
    use seeddesk_app_services::file_question::{SelectedFiles, SelectionKind};
    use std::os::unix::fs::MetadataExt;
    let scratch = seeddesk_app_storage::test_support::Directory::new("bluetooth-inspection-choice");
    let chosen = scratch.join("private-name.txt");
    scratch.write("private-name.txt", b"chosen bytes");
    let selected =
        SelectedFiles::capture(std::slice::from_ref(&chosen), SelectionKind::File, 0).unwrap();
    let inode = selected.files()[0].inode();
    std::fs::rename(&chosen, scratch.join("moved.txt")).unwrap();
    scratch.write("private-name.txt", b"replacement");
    let mut delivered = false;
    chooser::deliver_for_test(
        Action::CheckFileAccess,
        None,
        selected,
        |action, receipt, file, name| {
            assert_eq!(action, Action::CheckFileAccess);
            assert_eq!(receipt.inode(), inode);
            assert_eq!(file.metadata().unwrap().ino(), inode);
            assert!(name.is_empty(), "inspection never approves a remote name");
            delivered = true;
            Ok(())
        },
    )
    .unwrap();
    assert!(delivered);
}

#[test]
fn a_frozen_device_selection_never_rebinds_send_to_a_replacement_owner() {
    let app = super::super::fixture::app();
    let mut shown = app.snapshot;
    shown.provider = Some(provider());
    shown.binding = Some(binding());
    let mut observed = shown.clone();
    let mut panel = panel(Vec::new());
    let view = view();
    let chooser = Chooser::default();
    let path = super::super::fixture::HEADSET;
    panel.synchronize(
        Ok(&view),
        &observed,
        &shown,
        Some(path),
        Availability::synthetic(),
        &chooser,
    );
    assert!(panel
        .latest
        .iter()
        .flat_map(|r| &r.buttons)
        .any(|b| matches!(b.action, Action::Send { .. }) && b.enabled));
    observed.provider.as_mut().unwrap().unique_owner = ":1.88".into();
    observed.provider.as_mut().unwrap().bus_epoch += 1;
    observed.binding.as_mut().unwrap().owner = ":1.88".into();
    panel.synchronize(
        Ok(&view),
        &observed,
        &shown,
        Some(path),
        Availability::synthetic(),
        &chooser,
    );
    assert!(!panel
        .latest
        .iter()
        .flat_map(|r| &r.buttons)
        .any(|b| matches!(b.action, Action::Send { .. })));
}

#[test]
fn current_facts_reach_send_while_the_pointer_rests_on_the_radio_list() {
    let mut app = super::super::fixture::app();
    app.snapshot.provider = Some(provider());
    app.snapshot.binding = Some(binding());
    let displayed = app.snapshot.clone();
    let row = super::super::layout::compute(&app).list.rows[0].area;
    app.pointer_moved(f64::from(row.centre_x()), f64::from(row.centre_y()));
    let mut replacement = displayed.clone();
    replacement.provider.as_mut().unwrap().bus_epoch += 1;
    app.update(super::super::bluez::link::Update::Seen(Box::new(
        replacement.clone(),
    )));
    assert_eq!(app.snapshot, replacement);
    assert_eq!(app.exchange_snapshot(), &replacement);
}

#[test]
fn held_transfer_button_cannot_retarget_a_reused_native_path_or_a_later_row() {
    let original = button_row(3);
    let old = Target::Button(original.key, Box::new(original.buttons[0].action.clone()));
    let mut panel = panel(vec![original.clone(), button_row(4)]);
    let (x, y) = centre(panel.layout().area(Some(&old)).unwrap());
    panel.pointer_moved(x, y);
    panel.press();
    let replacement = button_row(5);
    panel.update(vec![replacement.clone(), button_row(4)]);
    assert_eq!(panel.shown[0], original);
    assert!(!panel.enabled(&old));
    panel.release();
    assert!(panel.effects.is_empty());
    panel.pointer_left();
    assert_eq!(panel.shown[0], replacement);
}

#[test]
fn deferred_new_rows_do_not_move_buttons_and_old_command_ids_never_select_replacements() {
    let original = button_row(3);
    let mut panel = panel(vec![original.clone()]);
    let command = panel.commands[0].0;
    let target = panel.commands[0].1.clone();
    let area = panel.layout().area(Some(&target));
    let (x, y) = centre(area.unwrap());
    panel.pointer_moved(x, y);
    panel.update(vec![button_row(9), original]);
    assert_eq!(panel.layout().area(Some(&target)), area);
    panel.pointer_left();
    assert!(panel.command(command));
    assert_eq!(
        panel.effects[0].action,
        Action::Request(p::Request::Stop {
            transfer: identity(3)
        })
    );
    panel.effects.clear();
    panel.update(vec![button_row(9)]);
    assert!(!panel.command(command));
    assert!(panel.effects.is_empty());
}

fn toolbar() -> Row {
    let mut row = Row::new(Key::Toolbar, "Bluetooth file transfers");
    row.button("Back to devices", Action::Back, Availability::disabled());
    row.button(
        "Check file access…",
        Action::CheckFileAccess,
        Availability::disabled(),
    );
    row
}
fn arriving(serial: u64, bytes: &str) -> Row {
    let mut row = button_row(serial);
    row.detail.push(format!("{bytes} of 8192 bytes"));
    row
}
#[track_caller]
fn middle_of(panel: &Panel, key: Key) -> (f64, f64) {
    let at = panel.shown.iter().position(|row| row.key == key).unwrap();
    let target = Target::Button(key, Box::new(panel.shown[at].buttons[0].action.clone()));
    centre(panel.layout().area(Some(&target)).unwrap())
}

#[test]
fn transfers_arrive_while_the_pointer_rests_off_their_rows() {
    let before = vec![toolbar(), arriving(3, "10")];
    let after = vec![toolbar(), arriving(9, "0"), arriving(3, "20")];
    let on_button = middle_of(&panel(before.clone()), Key::Toolbar);
    for (x, y) in [on_button, (270.0, 700.0)] {
        let mut panel = panel(before.clone());
        panel.pointer_moved(x, y);
        let pointed = panel.hovered.clone();
        assert!(panel.update(after.clone()));
        assert_eq!(panel.shown, after);
        panel.pointer_moved(x, y);
        assert_eq!(panel.hovered, pointed, "what is under the pointer stays");
    }
}

#[test]
fn a_transfer_under_the_pointer_holds_its_place_while_its_count_goes_on() {
    let mut panel = panel(vec![toolbar(), arriving(3, "10")]);
    let key = Key::Transfer(id(3));
    let (x, y) = middle_of(&panel, key);
    panel.pointer_moved(x, y);
    let held = panel.hovered.clone();
    assert!(held.is_some());
    panel.press();
    // The same rows saying something newer show it, held press and all.
    assert!(panel.update(vec![toolbar(), arriving(3, "20")]));
    assert_eq!(panel.shown[1].detail, ["20 of 8192 bytes"]);
    // A row arriving over it would move it, so it waits; the count does not.
    let after = vec![toolbar(), arriving(9, "0"), arriving(3, "30")];
    assert!(panel.update(after.clone()));
    assert_eq!(panel.shown, [toolbar(), arriving(3, "30")]);
    assert_eq!(middle_of(&panel, key), (x, y));
    panel.release();
    assert_eq!(panel.effects.len(), 1, "the press is still about its file");
    assert_eq!(panel.shown.len(), 2, "the pointer is still on the row");
    panel.pointer_moved(270.0, 700.0);
    assert_eq!(panel.shown, after);
}

#[test]
fn a_control_never_appears_under_a_resting_pointer() {
    let empty = vec![toolbar()];
    let arrived = vec![toolbar(), arriving(3, "0")];
    let (x, y) = middle_of(&panel(arrived.clone()), Key::Transfer(id(3)));
    let mut panel = panel(empty.clone());
    panel.pointer_moved(x, y);
    panel.update(arrived.clone());
    assert_eq!(panel.shown, empty);
    panel.pointer_moved(270.0, 700.0);
    assert_eq!(panel.shown, arrived);
}

#[test]
fn received_zero_bytes_and_unknown_size_never_become_a_completion_percentage() {
    english(|| {
        let mut v = view();
        v.snapshot.transfers.push(transfer(p::Phase::Retained {
            reason: p::RetainedReason::Stopped,
        }));
        let rows = presentation::rows(&v, Availability::synthetic());
        let row = rows.iter().find(|r| r.key == Key::Transfer(id(3))).unwrap();
        let text = row.detail.join(" ");
        assert!(text.contains("size unknown"));
        assert!(text.contains("Full transfer unconfirmed"));
        assert!(text.contains(&presentation::size(0)));
        assert!(!text.contains('%'));
        assert!(!text.contains("complete transfer"));
        assert!(row
            .buttons
            .iter()
            .any(|b| matches!(b.action, Action::Save { .. })));
    });
}

#[test]
fn reported_send_bytes_and_external_profile_uncertainty_remain_separate_visible_facts() {
    english(|| {
        let mut v = view();
        let mut t = transfer(p::Phase::Finished(p::Outcome::SentReported {
            advertised_size: 8192,
            observed_transferred: 4096,
        }));
        t.file = p::File::Send(p::SourceId {
            lease: 9,
            device: 2,
            inode: 8,
            display_name: "photo.jpg".into(),
            size: Some(8192),
        });
        t.received = None;
        t.progress = p::Progress {
            transferred: 4096,
            total: Some(8192),
        };
        v.snapshot.transfers.push(t);
        v.snapshot.provider_settlements.push(p::ProviderSettlement {
            actor: id(1),
            provider: Some(provider()),
            profile: p::ProfileFinalization::Unconfirmed {
                reason: "no positive removal receipt".into(),
            },
        });
        let rows = presentation::rows(&v, Availability::disabled());
        let sent = rows.iter().find(|r| r.key == Key::Transfer(id(3))).unwrap();
        assert!(sent
            .detail
            .iter()
            .any(|line| line.contains("Provider reports sent")
                && line.contains(&presentation::size(4096))
                && line.contains(&presentation::size(8192))));
        let warning = rows.iter().find(|r| r.key == Key::Provider(id(1))).unwrap();
        assert!(warning
            .detail
            .iter()
            .any(|line| line.contains("unconfirmed")));
        assert_eq!(
            warning.buttons[0].action,
            Action::Request(p::Request::AcknowledgeProvider {
                actor: id(1),
                provider: Some(provider())
            })
        );
        assert!(warning.buttons[0].enabled);
    });
}

#[test]
fn kept_outcome_alone_never_invents_a_retry_but_actual_incoming_hints_survive_row_dismissal() {
    let mut v = view();
    let data = received();
    let recovery = recovered_entry(1, true).entry.record;
    v.snapshot
        .transfers
        .push(transfer(p::Phase::Finished(p::Outcome::KeptReceivedData {
            data,
            recovery,
        })));
    let action = Action::Request(p::Request::RetryCleanup { request: id(3) });
    assert!(!presentation::rows(&v, Availability::disabled())
        .iter()
        .flat_map(|r| &r.buttons)
        .any(|b| b.action == action));
    v.receive_cleanup_requests.push(id(3));
    assert!(presentation::rows(&v, Availability::disabled())
        .iter()
        .flat_map(|r| &r.buttons)
        .any(|b| b.action == action && b.enabled));
    v.snapshot.transfers.clear();
    let rows = presentation::rows(&v, Availability::disabled());
    let cleanup = rows
        .iter()
        .find(|r| r.key == Key::ReceiveCleanup(id(3)))
        .unwrap();
    assert_eq!(cleanup.buttons[0].action, action);
    assert!(cleanup.buttons[0].enabled);
    v.receive_cleanup_requests.clear();
    assert!(!presentation::rows(&v, Availability::disabled())
        .iter()
        .any(|r| r.key == Key::ReceiveCleanup(id(3))));
}

#[test]
fn committed_publication_with_cleanup_failure_offers_retry_without_another_save_or_discard() {
    english(|| {
        let mut v = view();
        v.snapshot.transfers.push(transfer(p::Phase::Cleaning {
            outcome: p::Outcome::SavedReceivedData {
                bytes: 4096,
                destination: destination(),
                completeness: received().completeness,
            },
            error: Some("directory sync pending".into()),
        }));
        v.snapshot.transfers[0]
            .received
            .as_mut()
            .unwrap()
            .stage
            .bytes = 4096;
        let rows = presentation::rows(&v, Availability::synthetic());
        let row = rows.iter().find(|r| r.key == Key::Transfer(id(3))).unwrap();
        assert!(row.detail.join(" ").contains("Saved"));
        assert!(row.detail.iter().any(|s| s == "directory sync pending"));
        assert!(row.name.is_none());
        assert_eq!(row.buttons.len(), 1);
        assert_eq!(
            row.buttons[0].action,
            Action::Request(p::Request::RetryCleanup { request: id(3) })
        );
    });
}

fn recovered_entry(serial: u64, closed: bool) -> r::Item {
    r::Item {
        entry: r::Entry {
            id: r::Id {
                scan: id(8),
                serial,
            },
            record: p::RecoveryId {
                launch: id(1),
                scope_device: 2,
                scope_inode: 3,
                record: format!("stage-{serial}.json"),
                payload_device: 2,
                payload_inode: 12,
                bytes: 0,
            },
            origin: offer(3),
            historical_destination: destination(),
            data: if closed {
                r::Data::Closed(received())
            } else {
                r::Data::ClosureUnproven {
                    observed_bytes: 4096,
                }
            },
        },
        phase: if closed {
            r::EntryPhase::Available
        } else {
            r::EntryPhase::Quarantined
        },
    }
}

#[test]
fn quarantine_has_no_disposition_and_disabled_recovery_keeps_release_usable() {
    let mut v = view();
    v.snapshot.recovered.scans.push(r::Scan {
        id: id(8),
        closing: false,
        phase: r::ScanPhase::Ready,
        items: vec![recovered_entry(1, true), recovered_entry(2, false)],
        notices: Vec::new(),
    });
    for availability in [Availability::disabled(), Availability::synthetic()] {
        let rows = presentation::rows(&v, availability);
        let closed = rows
            .iter()
            .find(|r| {
                r.key
                    == Key::Recovered(r::Id {
                        scan: id(8),
                        serial: 1,
                    })
            })
            .unwrap();
        assert_eq!(closed.buttons.len(), 2);
        assert!(closed
            .buttons
            .iter()
            .all(|b| b.enabled == availability.permits_new()));
        let quarantine = rows
            .iter()
            .find(|r| {
                r.key
                    == Key::Recovered(r::Id {
                        scan: id(8),
                        serial: 2,
                    })
            })
            .unwrap();
        assert!(quarantine.buttons.is_empty());
        assert!(rows.iter().flat_map(|r| &r.buttons).any(|b| b.action
            == Action::Request(p::Request::Recovery(r::Request::Release { scan: id(8) }))
            && b.enabled));
    }
}

#[test]
fn keyboard_focus_is_deliberate_and_invalid_filename_cannot_approve_or_autofocus() {
    let mut v = view();
    v.snapshot.receive = Some(consent());
    v.snapshot.receive_ready = true;
    v.snapshot
        .transfers
        .push(transfer(p::Phase::AwaitingApproval));
    let mut panel = panel(presentation::rows(&v, Availability::synthetic()));
    assert!(panel.focus.is_none());
    let key = Key::Transfer(id(3));
    panel.fields.get_mut(&key).unwrap().set("../no");
    let target = approve_target(&panel);
    assert!(!panel.activate(target));
    assert!(panel.effects.is_empty());
    panel.fields.get_mut(&key).unwrap().set("my notes.txt");
    panel.focus = Some(Target::Name(key));
    assert!(!panel.key(KeyPress::Enter, PLAIN));
    assert!(panel.effects.is_empty());
    panel.key(KeyPress::Tab, PLAIN);
    panel.key(KeyPress::Enter, PLAIN);
    assert!(matches!(panel.effects[0].action, Action::Approve { .. }));
    assert_eq!(panel.effects[0].name.as_deref(), Some("my notes.txt"));
    panel.effects.clear();
    panel.focus = Some(Target::Name(key));
    panel.reveal_focus();
    let inventory = panel.inventory(512).unwrap();
    assert!(inventory["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| n["role"] == "text-field" && n["value"]["text"] == "my notes.txt"));

    // A hidden name is suggested without its dots, and refused with them.
    let offering = |name: &str| {
        let mut v = v.clone();
        if let p::File::Receive { offer, .. } = &mut v.snapshot.transfers[0].file {
            offer.remote_name = name.into();
        }
        self::panel(presentation::rows(&v, Availability::synthetic()))
    };
    let hinted = |panel: &Panel| {
        let words = panel.layout().words;
        let said: Vec<_> = words.iter().map(|words| words.text.as_str()).collect();
        said.join(" ").contains("does not start with a dot")
    };
    english(|| {
        let mut panel = offering(".bash_login");
        let row = panel.shown.iter().find(|row| row.key == key).unwrap();
        assert!(row.title.contains(".bash_login"), "the sender's own name");
        assert_eq!(panel.name(key), Some("bash_login"));
        assert!(panel.enabled(&approve_target(&panel)));
        assert!(!hinted(&panel));
        panel.fields.get_mut(&key).unwrap().set(".bash_login");
        assert!(!panel.enabled(&approve_target(&panel)));
        assert!(hinted(&panel));

        let panel = offering("...");
        assert_eq!(panel.name(key), Some(""));
        assert!(!panel.enabled(&approve_target(&panel)));
    });
}

#[test]
fn chooser_handoff_forwards_the_opened_file_after_rename_without_reopening_or_copying() {
    use seeddesk_app_services::file_question::{SelectedFiles, SelectionKind};
    use std::{fs, io::Read, os::unix::fs::MetadataExt};
    let scratch = seeddesk_app_storage::test_support::Directory::new("bluetooth-ui-files");
    let original = scratch.join("photo.txt");
    seeddesk_atomic_file::write(&original, b"chosen inode").unwrap();
    let selected =
        SelectedFiles::capture(std::slice::from_ref(&original), SelectionKind::File, 0).unwrap();
    let original_inode = selected.files()[0].inode();
    fs::rename(&original, scratch.join("moved.txt")).unwrap();
    seeddesk_atomic_file::write(&original, b"replacement").unwrap();
    let mut count = 0;
    chooser::deliver_for_test(
        Action::Send {
            device: device(),
            binding: binding(),
        },
        None,
        selected,
        |action, receipt, mut file, name| {
            count += 1;
            assert!(matches!(action, Action::Send { .. }));
            assert_eq!(name, "photo.txt");
            assert_eq!(receipt.path(), original);
            assert_eq!(file.metadata().unwrap().ino(), original_inode);
            let mut bytes = String::new();
            file.read_to_string(&mut bytes).unwrap();
            assert_eq!(bytes, "chosen inode");
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn radio_file_entry_preserves_existing_radio_actions_and_opens_only_the_pane() {
    let mut app = super::super::fixture::app();
    let power = app.powered();
    let before = app.snapshot.clone();
    super::super::fixture::press(&mut app, super::super::app::Target::Files);
    assert_eq!(app.effects, vec![super::super::app::Effect::OpenFiles]);
    assert_eq!(app.snapshot, before);
    assert_eq!(app.powered(), power);
}

#[test]
fn localized_narrow_layout_scrolls_with_shared_controls_and_reports_actual_hit_regions() {
    locale::CATALOG.validate().unwrap();
    for language in [
        seeddesk_locale::Language::English,
        seeddesk_locale::Language::German,
    ] {
        with_language(language, || {
            let mut v = view();
            v.snapshot.transfers.push(transfer(p::Phase::Retained {
                reason: p::RetainedReason::Stopped,
            }));
            let mut panel = panel(presentation::rows(&v, Availability::disabled()));
            panel.resized(224, 188);
            let key = Key::Transfer(id(3));
            let before = panel.name(key).unwrap().to_owned();
            Frame::render(224, 188, 1, |canvas| panel.paint(canvas))
                .keep(seeddesk_app_media::frame_png::keep);
            assert_eq!(panel.name(key), Some(before.as_str()));
            assert!(panel.layout().bar.is_shown());
            let targets = panel.targets();
            for target in targets {
                panel.focus = Some(target.clone());
                panel.reveal_focus();
                let layout = panel.layout();
                let area = layout
                    .area(Some(&target))
                    .unwrap()
                    .intersect(Rect::new(0, 0, 224, 188));
                assert!(!area.is_empty());
                let (x, y) = centre(area);
                let answer = panel.inspect(x, y).unwrap();
                assert!(!answer["nodes"].as_array().unwrap().is_empty());
            }
            let inventory = panel.inventory(3).unwrap();
            assert!(inventory["nodes"].as_array().unwrap().len() <= 3);
            assert_eq!(inventory["nodes_complete"], false);
        });
    }
}

#[test]
fn a_sender_going_past_its_announced_size_is_explained_as_the_reason_it_stopped() {
    let rows = |phase: p::Phase, exceeded: bool| {
        let mut t = transfer(phase);
        t.exceeded_announced_size = exceeded;
        t.stop_requested = true;
        t.progress = p::Progress {
            transferred: 9000,
            total: Some(8192),
        };
        let mut v = view();
        v.snapshot.transfers.push(t);
        let rows = presentation::rows(&v, Availability::synthetic());
        rows.into_iter()
            .find(|r| r.key == Key::Transfer(id(3)))
            .unwrap()
            .detail
    };
    let retained = || p::Phase::Retained {
        reason: p::RetainedReason::Stopped,
    };
    for (language, overrun, waiting, requested) in [
        (
            seeddesk_locale::Language::English,
            "The sender sent more than the size it announced, so the transfer was stopped.",
            "Waiting for the actual transfer and cleanup result.",
            "Stop requested. Waiting for the actual transfer and cleanup result.",
        ),
        (
            seeddesk_locale::Language::German,
            "Der Absender hat mehr gesendet als die angekündigte Größe. Die Übertragung wurde deshalb gestoppt.",
            "Das Ergebnis der Übertragung und Bereinigung steht noch aus.",
            "Stopp angefordert. Das Ergebnis der Übertragung und Bereinigung steht noch aus.",
        ),
    ] {
        with_language(language, || {
            let stopping = rows(p::Phase::Stopping, true);
            assert!(stopping.iter().any(|line| line == overrun));
            assert!(stopping.iter().any(|line| line == waiting));
            assert!(!stopping.iter().any(|line| line == requested));
            // The kept data offers the same choices as after the person's Stop.
            assert!(rows(retained(), true).iter().any(|line| line == overrun));
            let person = rows(p::Phase::Stopping, false);
            assert!(person.iter().any(|line| line == requested));
            assert!(!person.iter().any(|line| line == overrun));
            assert!(!rows(retained(), false).iter().any(|line| line == overrun));
        });
    }
}
