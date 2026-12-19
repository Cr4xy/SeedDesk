fn press_media_key(state: DesktopState, evdev_code: u32) -> (DesktopState, DesktopAction, bool) {
    media::stand_in();
    press_key(state, MOD_NONE, evdev_code)
}

/// Play/pause triggers host media transport, is swallowed from the focused client, and
/// intentionally displays no OSD.
#[test]
fn a_play_pause_key_asks_the_players_and_never_reaches_the_client() {
    let before = volume_state();
    let (state, action, consumed) = press_media_key(before.clone(), PLAY_PAUSE_EVDEV_CODE);
    assert!(consumed, "a media key never reaches the focused client");
    assert_eq!(action, DesktopAction::None);
    assert_eq!(media::asked_for(), vec![media::Transport::PlayPause]);
    assert!(
        volume_notice(&state).is_none(),
        "no panel is raised for a key whose effect is visible where it happened"
    );
    validate_migration(&before, &state).expect("a media key must leave a state the broker accepts");
}

#[test]
fn every_media_key_names_its_transport_and_pause_break_is_not_one() {
    for (code, transport) in [
        (PLAY_PAUSE_EVDEV_CODE, media::Transport::PlayPause),
        (PLAY_EVDEV_CODE, media::Transport::Play),
        (PLAY_CD_EVDEV_CODE, media::Transport::Play),
        (PAUSE_CD_EVDEV_CODE, media::Transport::Pause),
        (STOP_CD_EVDEV_CODE, media::Transport::Stop),
        (NEXT_SONG_EVDEV_CODE, media::Transport::Next),
        (PREVIOUS_SONG_EVDEV_CODE, media::Transport::Previous),
    ] {
        assert_eq!(media_key(code), Some(transport), "evdev code {code}");
        let (_, _, consumed) = press_media_key(volume_state(), code);
        assert!(consumed, "evdev code {code} is the desktop's");
        assert_eq!(media::asked_for(), vec![transport], "evdev code {code}");
    }
    // KEY_PAUSE is the Pause/Break key on a PC keyboard: an application's.
    assert_eq!(media_key(119), None);
    media::stand_in();
    let _ = press_key(volume_state(), MOD_NONE, 119);
    assert!(
        media::asked_for().is_empty(),
        "Pause/Break asks the players nothing"
    );
}

/// Media keys intentionally bypass the lock curtain so headset buttons still control playback after
/// the screen auto-locks.
#[test]
fn a_locked_desktop_answers_the_media_keys_over_its_curtain() {
    let mut before = volume_state();
    update_generation_state(&mut before, |generation| {
        generation.lock = Some(Lock::default());
    });
    let (state, _, consumed) = press_media_key(before.clone(), PLAY_PAUSE_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(media::asked_for(), vec![media::Transport::PlayPause]);
    assert!(
        owned_generation_state(&state).locked(),
        "and the screen is still locked"
    );
    assert_eq!(lock_secret_length(), 0, "nothing was typed at the field");
}

#[test]
fn a_media_key_is_the_desktops_under_every_modifier() {
    media::stand_in();
    let (_, _, consumed) = press_key(volume_state(), MOD_CTRL_SHIFT, NEXT_SONG_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(media::asked_for(), vec![media::Transport::Next]);
}

/// Key releases and broker-owned key notifications (status events rather than input offers) must
/// not trigger duplicate media actions.
#[test]
fn a_release_and_a_broker_owned_media_key_ask_nothing() {
    media::stand_in();
    let (state, _, consumed) =
        key_event(volume_state(), key_press(PLAY_PAUSE_EVDEV_CODE).released());
    assert!(!consumed, "a release is never taken from a client");
    let (_, _, consumed) = key_event(state, key_press(PLAY_PAUSE_EVDEV_CODE).broker_owned());
    assert!(
        !consumed,
        "the broker's own key is not given a second meaning"
    );
    assert!(media::asked_for().is_empty());
}

#[test]
fn a_held_media_key_does_not_repeat() {
    for code in [
        PLAY_PAUSE_EVDEV_CODE,
        NEXT_SONG_EVDEV_CODE,
        STOP_CD_EVDEV_CODE,
    ] {
        assert!(!key_repeats(key_press(code)));
    }
}

fn recalled_media_player(suffix: &str, owner: &str) -> media::PlayerId {
    media::PlayerId {
        socket: PathBuf::from("/private-buses/player"),
        bus_id: "1234567890abcdef1234567890abcdef".to_owned(),
        name: format!("{}{suffix}", media::NAME_PREFIX),
        owner: owner.to_owned(),
    }
}

/// Real key dispatch, host admission/completion and serialized migration;
/// only the external player replies are controlled by the test.
#[test]
fn a_completed_media_pause_group_survives_reload_without_resuming_independent_media() {
    for resume_key in [PLAY_EVDEV_CODE, PLAY_PAUSE_EVDEV_CODE] {
        media::stand_in();
        let film = recalled_media_player("film", ":1.10");
        let music = recalled_media_player("music", ":1.20");
        let (_, _, consumed) = press_key(volume_state(), MOD_NONE, PAUSE_CD_EVDEV_CODE);
        assert!(consumed);
        assert!(
            media::snapshot().is_err(),
            "queued presses cannot be lost at export"
        );
        let pending = media::begin_for_test().unwrap();
        assert!(
            media::snapshot().is_err(),
            "admitted work has not completed yet"
        );
        let mut receipts = Vec::new();
        media::complete_for_test(
            pending,
            &[
                (film.clone(), media::Status::Playing),
                (music.clone(), media::Status::Paused),
            ],
            |order| {
                assert!(
                    media::snapshot().is_err(),
                    "dispatch is not completed publication"
                );
                receipts.push(order.clone());
                Ok(())
            },
        );
        assert_eq!(
            receipts,
            vec![media::Order {
                player: film.clone(),
                method: "Pause"
            }]
        );
        let exported = serde_json::to_vec(&media::snapshot().unwrap()).unwrap();

        // This exercises the host/serde boundary. The integrated Export and
        // Restore request wiring is tested by the owning runtime coordinator.
        media::stand_in();
        media::restore(serde_json::from_slice(&exported).unwrap()).unwrap();
        let (_, _, consumed) = press_key(volume_state(), MOD_NONE, resume_key);
        assert!(consumed);
        media::complete_for_test(
            media::begin_for_test().unwrap(),
            &[
                (film.clone(), media::Status::Paused),
                (music.clone(), media::Status::Paused),
            ],
            |order| {
                receipts.push(order.clone());
                Ok(())
            },
        );
        assert_eq!(
            receipts,
            vec![
                media::Order {
                    player: film.clone(),
                    method: "Pause"
                },
                media::Order {
                    player: film,
                    method: "Play"
                },
            ]
        );
        assert_eq!(
            media::snapshot().unwrap(),
            media::TransportRecall::default()
        );
    }
}

#[test]
fn a_reloaded_media_group_never_selects_a_replacement_owner_or_bus() {
    let film = recalled_media_player("film", ":1.10");
    let music = recalled_media_player("music", ":1.20");
    for replacement_bus in [false, true] {
        media::stand_in();
        media::ask_for(media::Transport::Pause);
        media::complete_for_test(
            media::begin_for_test().unwrap(),
            &[(film.clone(), media::Status::Playing)],
            |_| Ok(()),
        );
        let exported = media::snapshot().unwrap();
        media::stand_in();
        media::restore(exported).unwrap();
        let mut replacement = film.clone();
        if replacement_bus {
            replacement.bus_id = "fedcba0987654321fedcba0987654321".to_owned();
        } else {
            replacement.owner = ":1.30".to_owned();
        }
        media::ask_for(media::Transport::Play);
        media::complete_for_test(
            media::begin_for_test().unwrap(),
            &[
                (replacement, media::Status::Paused),
                (music.clone(), media::Status::Paused),
            ],
            |order| panic!("a stale group must not widen to another player: {order:?}"),
        );
        assert_eq!(
            media::snapshot().unwrap(),
            media::TransportRecall::default()
        );
    }
}

#[test]
fn media_export_waits_for_every_admitted_and_newly_queued_completion() {
    media::stand_in();
    let film = recalled_media_player("film", ":1.10");
    media::ask_for(media::Transport::Pause);
    let pending = media::begin_for_test().unwrap();
    media::ask_for(media::Transport::Play);
    assert!(media::snapshot().is_err());
    assert!(media::restore(media::TransportRecall::default()).is_err());
    let mut receipts = Vec::new();
    media::complete_for_test(
        pending,
        &[(film.clone(), media::Status::Playing)],
        |order| {
            receipts.push(order.clone());
            Ok(())
        },
    );
    assert!(
        media::snapshot().is_err(),
        "a second accepted press is still queued"
    );
    media::complete_for_test(
        media::begin_for_test().unwrap(),
        &[(film.clone(), media::Status::Paused)],
        |order| {
            receipts.push(order.clone());
            Ok(())
        },
    );
    assert_eq!(
        receipts,
        vec![
            media::Order {
                player: film.clone(),
                method: "Pause"
            },
            media::Order {
                player: film,
                method: "Play"
            },
        ]
    );
    assert_eq!(
        media::snapshot().unwrap(),
        media::TransportRecall::default()
    );
}

#[test]
fn native_stop_then_explicit_play_retains_only_one_current_recipient() {
    media::stand_in();
    let film = recalled_media_player("film", ":1.10");
    let old = recalled_media_player("old", ":1.20");
    let mut receipts = Vec::new();
    let (_, _, consumed) = press_key(volume_state(), MOD_NONE, STOP_CD_EVDEV_CODE);
    assert!(consumed);
    media::complete_for_test(
        media::begin_for_test().unwrap(),
        &[
            (film.clone(), media::Status::Playing),
            (old.clone(), media::Status::Stopped),
        ],
        |order| {
            receipts.push(order.clone());
            Ok(())
        },
    );
    let exported = serde_json::to_vec(&media::snapshot().unwrap()).unwrap();
    media::stand_in();
    media::restore(serde_json::from_slice(&exported).unwrap()).unwrap();
    let (_, _, consumed) = press_key(volume_state(), MOD_NONE, PLAY_EVDEV_CODE);
    assert!(consumed);
    media::complete_with_capabilities_for_test(
        media::begin_for_test().unwrap(),
        &[
            (film.clone(), media::Status::Stopped),
            (old, media::Status::Stopped),
        ],
        std::slice::from_ref(&film),
        |order| {
            receipts.push(order.clone());
            Ok(())
        },
    );
    assert_eq!(
        receipts,
        vec![
            media::Order {
                player: film.clone(),
                method: "Stop"
            },
            media::Order {
                player: film,
                method: "Play"
            },
        ]
    );
    assert_eq!(
        media::snapshot().unwrap(),
        media::TransportRecall::default()
    );
}
