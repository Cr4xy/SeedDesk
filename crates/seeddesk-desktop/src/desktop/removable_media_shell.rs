//! Arrival notices and their action window: the session service decides eligibility and supported
//! removal ops, and this module only turns them into pressable notifications.
//! Notices never take the keyboard, obey Do Not Disturb, stay retained unread behind lock curtains
//! or modal tools, and dismissing keeps the device reachable in File Explorer.

use super::*;

use crate::removable_media::{self, Show};

const OUTCOME_BATCH: usize = 8;

/// Called once per broker round trip to fold the session device service into this generation; never
/// waits on a socket, reading only state already published by the worker.
pub(super) fn poll_removable_media(state: &mut DesktopState) -> DesktopAction {
    let generation = generation_state(state);
    let output = notification_output(state);
    let arrived = generation.clock;
    let popup_suppressed = generation.locked()
        || generation.authentication.is_some()
        || generation.snip.is_some()
        || generation.widget_picker.is_some();
    let center_open = generation.notification_center.is_some();
    let do_not_disturb = persistent_state(state).do_not_disturb;

    let mut notifications_to_raise = Vec::new();
    // Retiring each notice with the service as it is raised is what makes a
    // reloaded generation, a preview, or a second window unable to announce
    // the same insertion again: the service has no notice left to hand over.
    for arrival in removable_media::pending_arrivals() {
        let (summary, body, actions) = removable_media::notice_text(&arrival);
        notifications_to_raise.push(notification(
            NotificationOrigin::RemovableArrival {
                arrival: arrival.clone(),
            },
            summary,
            body,
            &actions,
            1,
        ));
        removable_media::announced(&arrival);
    }

    let mut withdrawn = removable_media::withdrawn_notices();
    // Retained origins survive generation replacement even though the new
    // worker's in-memory list of already-shown notices starts empty.
    if let Some(snapshot) = removable_media::snapshot() {
        for record in &generation_state(state).notifications.items {
            if let NotificationOrigin::RemovableArrival { arrival } = &record.origin {
                if snapshot.drive(&arrival.drive).is_none()
                    && arrival
                        .volume
                        .as_ref()
                        .is_none_or(|volume| snapshot.volume(volume).is_none())
                {
                    withdrawn.push(arrival.identity());
                }
            }
        }
    }
    let mut seen = Vec::new();
    withdrawn.retain(|notice| {
        if seen.contains(notice) {
            false
        } else {
            seen.push(notice.clone());
            true
        }
    });
    for notice in withdrawn {
        crate::cue::play_event(crate::cue::Event::DeviceRemoved);
        react_to(Happening::DeviceRemoved, None);
        withdraw_notification(state, &notice);
    }

    let mut action = DesktopAction::None;
    for outcome in removable_media::take_outcomes(OUTCOME_BATCH) {
        if let Some(review) = outcome.removal {
            notifications_to_raise.push(removal_notification(review));
        }
        if let Some(error) = outcome.error {
            let actions = if outcome.review {
                removable_media::review_actions()
            } else {
                Vec::new()
            };
            notifications_to_raise.push(notification(
                outcome_origin(outcome.notice),
                "Removable media".to_owned(),
                error,
                &actions,
                2,
            ));
        } else if let Some(message) = outcome.message {
            notifications_to_raise.push(notification(
                outcome_origin(outcome.notice),
                "Removable media".to_owned(),
                message,
                &[],
                1,
            ));
        }
        if let Some(show) = outcome.show {
            if removable_media::current_show(&show) {
                action = desktop_actions([action, open_explorer(state, show)]);
            } else {
                notifications_to_raise.push(notification(
                    outcome_origin(None),
                    "Removable media".into(),
                    "The device connection changed before its folder could be opened. Check the current device list."
                        .into(),
                    &[],
                    2,
                ));
            }
        }
    }
    if notifications_to_raise.is_empty() {
        return action;
    }
    let mut retired = Vec::new();
    update_generation_state(state, |generation| {
        for publication in notifications_to_raise {
            retired.extend(generation.notifications.accept_owned(
                publication,
                output,
                arrived,
                popup_suppressed,
                do_not_disturb,
                center_open,
            ));
        }
    });
    // NotificationState returns only displaced external owners; retained
    // shell origins never become bus retirement commands.
    for key in retired {
        notifications::retire(&key);
    }
    action
}

/// The compact card points to the complete typed plan in the detail view.
/// Notification bounds never truncate or discard the retained removal scope.
fn removal_notification(
    review: removable_media::RemovalConfirmation,
) -> (notifications::PublishedNotification, NotificationOrigin) {
    let actions = removable_media::removal_actions(&review.plan);
    let mut summary = format!("Remove {}?", review.plan.drive_title);
    if summary.chars().count() > notifications::MAX_SUMMARY_CHARS {
        summary = "Remove this drive?".into();
    }
    let mut body = review.plan.summary();
    if body.chars().count() > notifications::MAX_BODY_CHARS {
        body = "Review the complete removal plan before confirming.".into();
    }
    notification(
        NotificationOrigin::RemovableRemoval {
            notice: review.notice,
            plan: review.plan,
            scope: review.scope,
        },
        summary,
        body,
        &actions,
        1,
    )
}

fn withdraw_notification(
    state: &mut DesktopState,
    notice: &seeddesk_core::removable_devices_protocol::NoticeIdentity,
) {
    update_generation_state(state, |generation| {
        if !withdraw_owned_notice(&mut generation.notifications, notice) {
            return;
        }
        if let Some(center) = generation.notification_center.as_mut() {
            let count = generation.notifications.items.len();
            center.selected = center.selected.min(count.saturating_sub(1));
            center.first = center.first.min(count.saturating_sub(1));
        }
    });
}

fn withdraw_owned_notice(
    notifications: &mut NotificationState,
    notice: &seeddesk_core::removable_devices_protocol::NoticeIdentity,
) -> bool {
    let key = notice_key(notice);
    let Some(index) = notifications.items.iter().position(|record| {
        record.notification.key == key
            && matches!(
                &record.origin,
                NotificationOrigin::RemovableArrival { arrival }
                    if arrival.identity() == *notice
            )
    }) else {
        return false;
    };
    notifications.remove(index);
    true
}

fn notice_key(
    notice: &seeddesk_core::removable_devices_protocol::NoticeIdentity,
) -> notifications::NotificationKey {
    notifications::NotificationKey {
        instance: notice.drive.service.clone(),
        id: notice.notice,
    }
}

/// An answer keeps the exact arrival key; an independent message receives
/// its own actual creation identity, which cannot reset on generation reload.
fn outcome_origin(
    notice: Option<seeddesk_core::removable_devices_protocol::NoticeIdentity>,
) -> NotificationOrigin {
    match notice {
        Some(notice) => NotificationOrigin::RemovableAnswer { notice },
        None => NotificationOrigin::RemovableMessage {
            creation: uuid::Uuid::new_v4().simple().to_string(),
        },
    }
}

fn notification(
    origin: NotificationOrigin,
    summary: String,
    body: String,
    actions: &[(&str, &str)],
    urgency: u8,
) -> (notifications::PublishedNotification, NotificationOrigin) {
    // A notice over the limit would not be shown at all. A body can quote a
    // name a device chose, with its hidden characters named, so it is cut
    // instead, never inside a named character.
    let body = if body.chars().count() > notifications::MAX_BODY_CHARS {
        format!(
            "{}…",
            seeddesk_ui::hidden_characters::shorten(&body, notifications::MAX_BODY_CHARS - 1)
        )
    } else {
        body
    };
    let key = match &origin {
        NotificationOrigin::RemovableArrival { arrival } => notice_key(&arrival.identity()),
        NotificationOrigin::RemovableAnswer { notice }
        | NotificationOrigin::RemovableRemoval { notice, .. } => notice_key(notice),
        NotificationOrigin::RemovableMessage { creation } => notifications::NotificationKey {
            instance: creation.clone(),
            id: 1,
        },
        NotificationOrigin::External
        | NotificationOrigin::Portal { .. }
        | NotificationOrigin::ShellMessage { .. }
        | NotificationOrigin::LowSpace { .. }
        | NotificationOrigin::PrintJob { .. }
        | NotificationOrigin::Screenshot { .. }
        | NotificationOrigin::FingerprintInvitation { .. } => {
            unreachable!("this producer owns removable notices")
        }
    };
    (
        notifications::PublishedNotification {
            key,
            app_name: "SeedDesk".to_owned(),
            desktop_entry: Some(FILE_EXPLORER_APPLICATION_ID.to_owned()),
            summary,
            body,
            urgency,
            icon: None,
            actions: actions
                .iter()
                .map(|(key, label)| notifications::NotificationAction {
                    key: (*key).to_owned(),
                    label: (*label).to_owned(),
                })
                .collect(),
        },
        origin,
    )
}

fn open_explorer(state: &DesktopState, show: Show) -> DesktopAction {
    let applications = catalog_applications();
    let Some(application) = applications
        .iter()
        .find(|application| application.id == FILE_EXPLORER_APPLICATION_ID)
    else {
        return DesktopAction::None;
    };
    let Some(rectangle) = application_placement(
        state.pointer,
        &sized_outputs(state),
        application.width,
        application.height,
    ) else {
        return DesktopAction::None;
    };
    let mut parameters = BTreeMap::new();
    if let (Show::Directory { path, .. }, true) = (&show, application.open_path) {
        use std::os::unix::ffi::OsStringExt;
        parameters.insert(
            REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
            path.clone().into_os_string().into_vec(),
        );
    }
    // A launch the broker would refuse is not attempted: a mount point longer
    // than the bound leaves the volume mounted and the sidebar showing it,
    // rather than bringing a launch down.
    let spec = repository_program_spec(application);
    if validate_launch_parameters(&spec, &parameters).is_err() {
        return DesktopAction::None;
    }
    launch_application(&application.id, rectangle, LaunchSize::Desktop, parameters)
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_core::removable_devices_protocol::{Arrival, ArrivalAction, Attachment, Removal};

    const SERVICE: &str = "11111111111111111111111111111111";

    fn arrival(service: &str) -> Arrival {
        Arrival {
            notice: 4,
            title: "STICK".into(),
            detail: "16 GB · vfat".into(),
            primary: Some(ArrivalAction::Open),
            removal: Some(Removal::SafelyRemove),
            drive: Attachment::new(service, "drives/Stick", 1),
            volume: Some(Attachment::new(service, "drives/Stick/volume", 1)),
        }
    }

    fn removal_snapshot() -> seeddesk_core::removable_devices_protocol::Snapshot {
        use seeddesk_core::removable_devices_protocol as wire;
        let raised = arrival(SERVICE);
        let volume = raised.volume.unwrap();
        let path = PathBuf::from("/media/auto-open");
        wire::Snapshot {
            service: SERVICE.into(),
            revision: 1,
            management: Some(wire::Management::Available),
            volumes: vec![wire::Volume {
                attachment: volume,
                drive: raised.drive,
                title: "STICK".into(),
                detail: String::new(),
                state: wire::VolumeState::Mounted,
                mount_point: Some(path),
                filesystem: Some("vfat".into()),
                size: 16,
                read_only: false,
                eligible: true,
                carries_the_system: false,
                configured: false,
                activity: None,
                failure: None,
                image_source: None,
                unlock_declined: false,
            }],
            ..wire::Snapshot::default()
        }
    }

    #[test]
    fn removal_cards_require_full_detail_review_and_a_fresh_press_on_current_content() {
        use seeddesk_core::removable_devices_protocol as wire;
        struct Cleanup(Option<Instant>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                FIXED_KEYBOARD_CLOCK.with(|clock| clock.set(self.0));
                close_notification_detail();
                reset_notification_presentation();
            }
        }
        let _cleanup = Cleanup(FIXED_KEYBOARD_CLOCK.with(Cell::get));
        fix_keyboard_clock(keyboard_now());
        close_notification_detail();
        close_tray_overflow();
        reset_notification_presentation();
        let mut state = crate::desktop::tests::desk_state();
        let arrival = arrival(SERVICE);
        let snapshot = removal_snapshot();
        let drive = wire::Drive {
            attachment: arrival.drive.clone(),
            title: "STICK".into(),
            detail: String::new(),
            size: 64,
            detachable: true,
            media_removable: false,
            ejectable: false,
            can_power_off: true,
            media_available: true,
            sibling_id: String::new(),
            connection_bus: "usb".into(),
            seat: String::new(),
            eligible: true,
            activity: None,
            failure: None,
            image: None,
        };
        let review = |replacement: bool| {
            let mut volumes = (0..64)
                .map(|number| {
                    let mut volume = snapshot.volumes[0].clone();
                    volume.attachment.hardware = format!("drives/Stick/volume-{number}");
                    volume.title =
                        format!("Filesystem {number:02} with documents to finish writing");
                    volume
                })
                .collect::<Vec<_>>();
            volumes.last_mut().unwrap().title = if replacement {
                "FINAL-AFFECTED-FILESYSTEM-OF-CURRENT-PLAN"
            } else {
                "FINAL-AFFECTED-FILESYSTEM-OF-OLD-PLAN"
            }
            .into();
            removable_media::RemovalConfirmation {
                notice: arrival.identity(),
                plan: wire::plan_removal(&drive, &volumes, std::slice::from_ref(&drive)),
                scope: wire::removal_scope(&drive, &volumes, std::slice::from_ref(&drive)),
            }
        };
        let original = review(false);
        assert!(original.plan.summary().chars().count() > notifications::MAX_BODY_CHARS);
        let publication = removal_notification(original);
        let key = publication.0.key.clone();
        assert!(publication.0.is_valid());
        assert!(publication.1.valid_for(&publication.0));
        update_generation_state(&mut state, |generation| {
            accept(&mut generation.notifications, publication);
        });
        open_notification_center(&mut state, 0);
        refresh_scene(&mut state);
        fix_keyboard_clock(keyboard_now() + BAR_SETTLE);
        let card = notification_center_layout(&state).unwrap().rows[0]
            .card
            .actions[0];
        state.pointer = Point {
            x: f64::from(card.x + card.width / 2),
            y: f64::from(card.y + card.height / 2),
        };
        let press = notification_button_at(&state).expect("the ordinary card action is offered");
        let (action, requests) =
            removable_media::with_test_requests(|| dispatch_notification_press(&mut state, press));
        assert_eq!(action, DesktopAction::None);
        assert!(
            requests.is_empty(),
            "the compact card must disclose the full scope before removal"
        );
        let detail = open_notification_detail(&state).expect("the card opens the full review");
        assert!(!detail.actions_live && detail.scrollbar.is_some());
        let confirmation = detail.actions[0].0;
        state.pointer = Point {
            x: f64::from(confirmation.x + confirmation.width / 2),
            y: f64::from(confirmation.y + confirmation.height / 2),
        };
        assert!(notification_detail_press_at(&state).is_none());
        assert!(
            press_shell_button(&state).is_none(),
            "an unreviewed action cannot capture a held press"
        );
        let end = KeyPress {
            press_serial: 0,
            modifiers: ShortcutModifiers::default(),
            other_modifiers: false,
            physical_modifiers: None,
            evdev_code: END_EVDEV_CODE,
            keysym: 0,
            state: ShortcutKeyState::Pressed,
            broker_owned: false,
            remote: false,
            text: None,
        };
        let (action, requests) =
            removable_media::with_test_requests(|| handle_notification_detail_key(&mut state, end));
        assert_eq!(action, Some((DesktopAction::None, true)));
        assert!(requests.is_empty(), "End only reviews the plan");
        assert!(open_notification_detail(&state).unwrap().actions_live);
        assert!(
            release_shell_button(&state).is_none(),
            "the press begun before full review cannot acquire approval on release"
        );
        assert!(press_shell_button(&state).is_some());
        let before_scroll = notification_detail_press_at(&state).unwrap();
        let (action, requests) = removable_media::with_test_requests(|| {
            assert_eq!(
                handle_notification_detail_key(
                    &mut state,
                    KeyPress {
                        evdev_code: HOME_EVDEV_CODE,
                        ..end
                    }
                ),
                Some((DesktopAction::None, true))
            );
            handle_notification_detail_key(&mut state, end)
        });
        assert_eq!(action, Some((DesktopAction::None, true)));
        assert!(requests.is_empty());
        assert!(open_notification_detail(&state).unwrap().actions_live);
        assert!(
            release_shell_button(&state).is_none(),
            "Home and End retire an already reviewed held press"
        );
        let (action, requests) = removable_media::with_test_requests(|| {
            dispatch_notification_detail_press(&mut state, before_scroll)
        });
        assert_eq!(action, DesktopAction::None);
        assert!(
            requests.is_empty(),
            "direct dispatch cannot reuse the pre-scroll review proof"
        );
        assert!(open_notification_detail(&state).is_some());
        let held = notification_detail_press_at(&state)
            .expect("only a fresh press after scrolling can confirm");
        let current = review(true);
        let current_scope = current.scope.clone();
        let complete = current.plan.summary();
        let replacement = removal_notification(current);
        update_generation_state(&mut state, |generation| {
            accept(&mut generation.notifications, replacement);
        });
        assert!(!open_notification_detail(&state).unwrap().actions_live);
        let (action, requests) = removable_media::with_test_requests(|| {
            dispatch_notification_detail_press(&mut state, held)
        });
        assert_eq!(action, DesktopAction::None);
        assert!(
            requests.is_empty(),
            "a held confirmation cannot approve replacement content"
        );
        state.pointer = Point { x: 40.0, y: 40.0 };
        refresh_scene(&mut state);
        fix_keyboard_clock(keyboard_now() + BAR_SETTLE);
        let (action, requests) = removable_media::with_test_requests(|| {
            invoke_notification(&mut state, &key, "confirm_remove")
        });
        assert_eq!(action, DesktopAction::None);
        assert!(
            requests.is_empty(),
            "reopening review is still not confirmation"
        );
        let detail = open_notification_detail(&state).unwrap();
        assert!(
            !detail.actions_live,
            "replacement content needs its own complete review"
        );
        state.pointer = Point {
            x: f64::from(detail.text.x + 1),
            y: f64::from(detail.text.y + 1),
        };
        assert!(scroll_notification_detail(&mut state, 1_000.0));
        let detail = open_notification_detail(&state).unwrap();
        assert!(
            detail.actions_live,
            "the scrolled end enables a fresh confirmation"
        );
        let final_name = "FINAL-AFFECTED-FILESYSTEM-OF-CURRENT-PLAN";
        let final_start = complete.find(final_name).unwrap();
        let final_end = final_start + final_name.len() - 1;
        for byte in [final_start, final_end] {
            assert!(
                detail
                    .lines
                    .iter()
                    .filter(|(_, line)| line.part == NotificationDetailPart::Body)
                    .filter_map(|(_, line)| line.line.as_ref())
                    .flat_map(|line| &line.clusters)
                    .any(|cluster| cluster.source.contains(&byte)),
                "the complete final affected filesystem is reachable in the scrolled plan"
            );
        }
        state.pointer = Point {
            x: f64::from(detail.copy.x + detail.copy.width / 2),
            y: f64::from(detail.copy.y + detail.copy.height / 2),
        };
        let copy = notification_detail_press_at(&state).unwrap();
        let DesktopAction::SetClipboard { contents, .. } =
            dispatch_notification_detail_press(&mut state, copy)
        else {
            panic!("Copy uses the full detail content")
        };
        let ClipboardSource::Text { text } = &contents[0].source else {
            panic!("notification copy is text")
        };
        assert!(
            text.ends_with(&complete),
            "Copy preserves the full plan beyond the card's body bound"
        );
        let detail = open_notification_detail(&state).unwrap();
        let confirmation = detail.actions[0].0;
        state.pointer = Point {
            x: f64::from(confirmation.x + confirmation.width / 2),
            y: f64::from(confirmation.y + confirmation.height / 2),
        };
        let fresh = notification_detail_press_at(&state).unwrap();
        let (action, requests) = removable_media::with_test_requests(|| {
            dispatch_notification_detail_press(&mut state, fresh)
        });
        assert_eq!(action, DesktopAction::None);
        assert!(
            matches!(requests.as_slice(), [wire::Request::Remove { drive, action: Removal::SafelyRemove, scope }] if drive == &current_scope.drive && scope == &current_scope)
        );
        let short = removal_notification(removable_media::RemovalConfirmation {
            notice: arrival.identity(),
            plan: wire::plan_removal(&drive, &snapshot.volumes, std::slice::from_ref(&drive)),
            scope: wire::removal_scope(&drive, &snapshot.volumes, std::slice::from_ref(&drive)),
        });
        update_generation_state(&mut state, |generation| {
            accept(&mut generation.notifications, short);
        });
        state.pointer = Point { x: 40.0, y: 40.0 };
        refresh_scene(&mut state);
        let (_, requests) = removable_media::with_test_requests(|| {
            invoke_notification(&mut state, &key, "confirm_remove")
        });
        assert!(requests.is_empty());
        let short = open_notification_detail(&state).unwrap();
        assert!(
            short.scrollbar.is_none() && short.actions_live,
            "a short plan is fully reviewed when it fits in the displayed view"
        );
    }

    #[test]
    fn actionless_removal_plans_show_the_current_refusal_without_confirmation() {
        struct Cleanup;
        impl Drop for Cleanup {
            fn drop(&mut self) {
                reset_notification_presentation();
            }
        }
        let _cleanup = Cleanup;
        reset_notification_presentation();
        let outcome = removable_media::actionless_removal_outcome();
        assert!(outcome.error.is_none());
        let review = outcome.removal.unwrap();
        assert_eq!(review.plan.action, None);
        assert_eq!(review.scope.action, None);
        let refusal = review.plan.refusal.as_ref().unwrap().clone();
        let publication = removal_notification(review.clone());
        assert!(publication.0.actions.is_empty());
        assert!(publication.1.valid_for(&publication.0));
        let mut state = crate::desktop::tests::desk_state();
        let key = publication.0.key.clone();
        update_generation_state(&mut state, |generation| {
            accept(&mut generation.notifications, publication.clone());
            assert_eq!(generation.notifications.items.len(), 1);
        });
        let content = notification_content(&state, &key).unwrap();
        assert_eq!(content.body_text().as_ref(), refusal);
        assert_eq!(content.notification.body, refusal);
        let (_, requests) = removable_media::with_test_requests(|| {
            assert!(!removable_media::confirm_removal(
                &review.notice,
                &review.scope
            ));
            assert_eq!(
                content.invoke_after_review(&mut state, "confirm_remove", true),
                DesktopAction::None
            );
        });
        assert!(requests.is_empty());
        for mismatch in ["action", "drive", "scope", "button"] {
            let mut invalid = publication.clone();
            let NotificationOrigin::RemovableRemoval { scope, .. } = &mut invalid.1 else {
                unreachable!();
            };
            match mismatch {
                "action" => scope.action = Some(Removal::SafelyRemove),
                "drive" => scope.drive.arrival += 1,
                "scope" => scope.drives.clear(),
                "button" => invalid.0.actions.push(notifications::NotificationAction {
                    key: "confirm_remove".into(),
                    label: "Safely Remove".into(),
                }),
                _ => unreachable!(),
            }
            assert!(!invalid.1.valid_for(&invalid.0), "{mismatch}");
        }
    }

    fn raised(arrival: Arrival) -> (notifications::PublishedNotification, NotificationOrigin) {
        let (summary, body, actions) = removable_media::notice_text(&arrival);
        notification(
            NotificationOrigin::RemovableArrival { arrival },
            summary,
            body,
            &actions,
            1,
        )
    }

    fn accept(
        state: &mut NotificationState,
        publication: (notifications::PublishedNotification, NotificationOrigin),
    ) -> Vec<notifications::NotificationKey> {
        state.accept_owned(publication, 0, None, false, false, false)
    }

    #[test]
    fn a_device_notice_is_a_valid_shell_notification_with_its_own_instance() {
        let (raised, origin) = raised(arrival(SERVICE));
        assert!(raised.is_valid(), "{raised:?}");
        assert!(origin.valid_for(&raised));
        assert_eq!(raised.key.instance, SERVICE);
        assert_eq!(raised.actions.len(), 2);
        assert_eq!(raised.desktop_entry.as_deref(), Some("file-explorer"));
    }

    #[test]
    fn a_long_device_message_is_cut_rather_than_dropped() {
        let (notice, origin) = notification(
            outcome_origin(None),
            "Removable media".into(),
            "a".repeat(3000),
            &[],
            1,
        );
        assert!(notice.is_valid(), "{notice:?}");
        assert!(origin.valid_for(&notice));
        assert!(notice.body.ends_with('…'));
        assert_eq!(notice.body.chars().count(), notifications::MAX_BODY_CHARS);
    }

    #[test]
    fn an_answer_replaces_the_notice_it_answers_and_stands_alone_otherwise() {
        let subject = arrival(SERVICE);
        let mut state = NotificationState::default();
        accept(&mut state, raised(subject.clone()));
        let answer = notification(
            outcome_origin(Some(subject.identity())),
            "Removable media".into(),
            "Unmounted STICK.".into(),
            &[],
            1,
        );
        assert_eq!(answer.0.key, notice_key(&subject.identity()));
        accept(&mut state, answer);
        assert_eq!(state.items.len(), 1);
        assert!(matches!(
            state.items[0].origin,
            NotificationOrigin::RemovableAnswer { .. }
        ));
        assert!(state.items[0].notification.actions.is_empty());
        let first = notification(
            outcome_origin(None),
            "Result".into(),
            "First".into(),
            &[],
            1,
        );
        let second = notification(
            outcome_origin(None),
            "Result".into(),
            "Second".into(),
            &[],
            1,
        );
        assert_ne!(first.0.key, second.0.key);
        assert_ne!(first.0.key, notice_key(&subject.identity()));
        assert!(first.0.is_valid() && first.1.valid_for(&first.0));
        assert!(second.0.is_valid() && second.1.valid_for(&second.0));
    }

    #[test]
    fn a_notification_from_a_real_application_is_not_answered_here() {
        let mut state = NotificationState::default();
        let (mut external, _) = raised(arrival(SERVICE));
        external.key.instance = "0123456789abcdef0123456789abcdef".into();
        state.accept(
            notifications::NotificationEvent::Notify {
                notification: external,
                fresh: true,
            },
            0,
            None,
            false,
            false,
            false,
        );
        assert!(state.items[0].external());
        assert!(matches!(
            state.items[0].origin,
            NotificationOrigin::External
        ));
    }

    #[test]
    fn retained_origins_survive_reload_without_reusing_another_services_notice() {
        let first = arrival(SERVICE);
        let second = arrival("22222222222222222222222222222222");
        let mut state = NotificationState::default();
        accept(&mut state, raised(first.clone()));
        accept(&mut state, raised(second.clone()));
        assert_eq!(state.items.len(), 2);
        assert_ne!(
            state.items[0].notification.key,
            state.items[1].notification.key
        );
        let mut restored: NotificationState =
            serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        assert!(restored.valid());
        assert_eq!(restored, state);
        let first_answer = notification(
            outcome_origin(Some(first.identity())),
            "Result".into(),
            "Finished".into(),
            &[],
            1,
        );
        accept(&mut restored, first_answer);
        let answered = restored.clone();
        accept(&mut restored, raised(first.clone()));
        assert_eq!(
            restored, answered,
            "a delayed arrival must not revive an answered question"
        );
        assert!(!withdraw_owned_notice(&mut restored, &first.identity()));
        assert_eq!(
            restored, answered,
            "withdrawal must retain the answer popup"
        );
        assert!(withdraw_owned_notice(&mut restored, &second.identity()));
        assert_eq!(restored.items.len(), 1);
        assert_eq!(restored.popups, vec![notice_key(&first.identity())]);
        accept(&mut restored, raised(second.clone()));
        assert!(restored.items.iter().any(|record| {
            matches!(
                &record.origin,
                NotificationOrigin::RemovableArrival { arrival }
                    if arrival.identity() == second.identity()
            )
        }));
    }

    #[test]
    fn forged_origins_and_external_close_events_cannot_take_a_shell_notice() {
        let publication = raised(arrival(SERVICE));
        let mut state = NotificationState::default();
        let mut wrong_key = publication.clone();
        wrong_key.0.key.instance = "22222222222222222222222222222222".into();
        accept(&mut state, wrong_key);
        let mut wrong_action = publication.clone();
        wrong_action.0.actions[0].key = "unlock".into();
        accept(&mut state, wrong_action);
        assert!(state.items.is_empty());
        accept(&mut state, publication.clone());
        let original = state.clone();
        let mut another_subject = arrival(SERVICE);
        another_subject.drive.hardware = "drives/Other".into();
        accept(&mut state, raised(another_subject));
        assert_eq!(
            state, original,
            "the same presentation key cannot donate another subject"
        );
        state.accept(
            notifications::NotificationEvent::InstanceGone {
                instance: publication.0.key.instance.clone(),
            },
            0,
            None,
            false,
            false,
            false,
        );
        state.accept(
            notifications::NotificationEvent::Notify {
                notification: publication.0,
                fresh: true,
            },
            0,
            None,
            false,
            false,
            false,
        );
        assert_eq!(state, original);
        let removed = state.remove(0).unwrap();
        assert!(
            !removed.external(),
            "dismissal cannot address an external notification host"
        );
    }
}
