fn status_document() -> crate::lock_card::Document {
    use crate::lock_card::{Content, Document, Row, Value, SCHEMA};
    Document {
        schema: SCHEMA,
        title: "External application".into(),
        expires_at_ms: None,
        content: Content::Status {
            rows: vec![Row {
                label: "Task".into(),
                value: Value::Countdown {
                    ends_at_ms: u64::MAX,
                    finished: "Finished".into(),
                },
            }],
        },
    }
}

#[test]
fn external_lock_cards_are_bounded_data_and_survive_without_a_publisher() {
    use crate::lock_card::{self, Content, Value};
    let directory = tempfile::tempdir().unwrap();
    let document = status_document();
    lock_card::publish(directory.path(), "org.example.external", &document).unwrap();
    let cards = read_status_cards(directory.path(), &[]);
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].document, document);
    assert!(!document.valid("../outside"));
    let mut invalid = document.clone();
    invalid.title = "x".repeat(lock_card::MAX_TEXT_CHARS + 1);
    assert!(!invalid.valid("valid"));
    invalid.title = "fake\nPassphrase".into();
    assert!(!invalid.valid("valid"));
    if let Content::Status { rows } = &mut invalid.content {
        rows.resize(lock_card::MAX_ROWS + 1, rows[0].clone());
    }
    invalid.title = "Valid".into();
    assert!(!invalid.valid("valid"));
    assert_eq!(
        Value::Countdown {
            ends_at_ms: 2000,
            finished: "Finished".into()
        }
        .reading(1999),
        "00:00:01"
    );
    assert_eq!(
        Value::Countdown {
            ends_at_ms: 2000,
            finished: "Finished".into()
        }
        .reading(2000),
        "Finished"
    );
    assert_eq!(
        Value::Elapsed {
            since_ms: u64::MAX,
            accumulated_ms: 60000
        }
        .reading(0),
        "00:01:00"
    );
    assert_eq!(
        Value::Elapsed {
            since_ms: 0,
            accumulated_ms: u64::MAX
        }
        .reading(u64::MAX),
        "999999:59:59"
    );
}

#[test]
fn malicious_files_cannot_block_or_replace_good_lock_cards() {
    use crate::lock_card;
    use std::os::unix::fs::symlink;
    let directory = tempfile::tempdir().unwrap();
    let root = lock_card::directory(directory.path());
    lock_card::publish(directory.path(), "good", &status_document()).unwrap();
    seeddesk_atomic_file::write(root.join("bad.json"), b"{broken").unwrap();
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt builds the fixture before anything reads it
    let huge = fs::File::create(root.join("huge.json")).unwrap();
    huge.set_len(lock_card::MAX_BYTES + 1).unwrap();
    symlink(root.join("good.json"), root.join("link.json")).unwrap();
    let fifo = std::ffi::CString::new(root.join("pipe.json").as_os_str().as_bytes()).unwrap();
    // SAFETY: the path is a valid NUL-terminated temporary fixture name.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    fs::create_dir(root.join("directory.json")).unwrap();
    let cards = read_status_cards(directory.path(), &[]);
    assert_eq!(
        cards
            .iter()
            .map(|card| card.id.as_str())
            .collect::<Vec<_>>(),
        ["good"]
    );
}

#[test]
fn stalled_card_worker_never_holds_input_and_has_a_bounded_mailbox() {
    use std::sync::mpsc;
    let (started, start) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let (ended, end) = mpsc::channel();
    let mut worker = CardWorker::start(move || {
        started.send(()).unwrap();
        let _ = wait.recv();
        ended.send(()).unwrap();
        42
    })
    .unwrap();
    assert_eq!(worker.poll(Duration::ZERO), None);
    start.recv_timeout(Duration::from_secs(30)).unwrap();
    // These calls complete while the worker is deliberately still blocked.
    for _ in 0..100 {
        assert_eq!(worker.poll(Duration::ZERO), None);
    }
    let state = type_passphrase(locked_state(), "right");
    let (_, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert_eq!(
        action,
        DesktopAction::RespondSession {
            attempt: 0,
            prompt: 1,
            response: SessionResponse::copy_of("right").unwrap()
        }
    );
    drop(worker);
    release.send(()).unwrap();
    end.recv_timeout(Duration::from_secs(30)).unwrap();
}

#[test]
fn any_publishers_newest_forecast_is_the_card_and_no_private_file_is_read() {
    use std::time::{Duration, SystemTime};
    let home = tempfile::tempdir().unwrap();
    let noon = 1_757_073_600_i64;
    let cards = crate::lock_card::directory(&lock_card_state_home(home.path()));
    fs::create_dir_all(&cards).unwrap();
    let write = |name: &str, document: &serde_json::Value, written: SystemTime| {
        let path = cards.join(name);
        seeddesk_atomic_file::write(&path, serde_json::to_vec(document).unwrap()).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(written)
            .unwrap();
    };
    let earlier = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let later = earlier + Duration::from_secs(60);

    // An application's own cache is its private business: a forecast reaches
    // a locked screen only when a program publishes one.
    let private = home
        .path()
        .join(".local/state/some-forecaster/forecast.json");
    fs::create_dir_all(private.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(&private, br#"{"schema":1,"place":{"name":"Hidden"}}"#).unwrap();
    assert_eq!(read_forecast_provider(home.path(), noon, &[]), None);

    // Any publisher's name will do, and none is reserved.
    let mut sky = published_forecast(noon);
    write("sky-watcher.json", &sky, earlier);
    let report = read_forecast_provider(home.path(), noon, &[]).expect("a published forecast");
    assert_eq!(report.place, "Berlin");

    // Picks the most recently published valid forecast; the legacy "weather.json" name has no
    // special priority and is treated like any other publisher.
    sky["content"]["place"] = serde_json::json!("Hamburg");
    write("weather.json", &sky, later);
    assert_eq!(
        read_forecast_provider(home.path(), noon, &[])
            .unwrap()
            .place,
        "Hamburg"
    );

    // A broken or expired newer document hides nothing.
    seeddesk_atomic_file::write(cards.join("broken.json"), b"not a card").unwrap();
    let mut expired = published_forecast(noon);
    expired["content"]["place"] = serde_json::json!("Expired");
    expired["expires_at_ms"] = serde_json::json!(noon * 1000);
    write("expired.json", &expired, later + Duration::from_secs(60));
    assert_eq!(
        read_forecast_provider(home.path(), noon, &[])
            .unwrap()
            .place,
        "Hamburg"
    );

    // A status card beside it is not a forecast, and a forecast is not a
    // status card.
    let status =
        serde_json::json!({"schema":1,"title":"Build","content":{"kind":"status","rows":[]}});
    write("build.json", &status, later + Duration::from_secs(120));
    assert_eq!(
        read_forecast_provider(home.path(), noon, &[])
            .unwrap()
            .place,
        "Hamburg"
    );
    assert!(read_status_cards(&lock_card_state_home(home.path()), &[])
        .iter()
        .all(|card| matches!(
            card.document.content,
            crate::lock_card::Content::Status { .. }
        )));
}

#[test]
fn lock_cards_preserve_weather_geometry_and_password_delivery_at_every_scale() {
    hold_lock_forecast(Some(sample_forecast()));
    let mut base = locked_state();
    base.outputs = vec![rect(0, 0, 1920, 1080)];
    rehome_displays(&mut base);
    let old_layout = lock_layout(base.outputs[0]).unwrap();
    let mut cards = Vec::new();
    for i in 0..8 {
        cards.push(PublishedCard {
            id: format!("external-{i}"),
            document: status_document(),
        });
    }
    hold_lock_cards(cards);
    for scale in scale_steps() {
        let mut state = base.clone();
        state.displays[0].scale_percent = scale;
        let state = migrate_state(state);
        let area = lock_cards_area(&state).unwrap();
        let inventory = shell_ui_inventory(&state);
        assert_eq!(inventory.nodes_complete, inventory.nodes_total.is_some());
        assert!(
            inventory.nodes.iter().any(|node| node.role == "label"
                && node.label.starts_with("External application · Task:")),
            "the rendered cards must appear in the actual shell inventory"
        );
        validate_widget_inventory_payload(&inventory).unwrap();
        assert!(!SceneRect::from_logical(area).intersects(old_layout.field));
        assert!(!SceneRect::from_logical(area).intersects(old_layout.messages));
        assert!(!SceneRect::from_logical(area).intersects(old_layout.forecast.unwrap()));
        assert_eq!(
            lock_layout(state.outputs[0]).unwrap().forecast,
            old_layout.forecast
        );
        assert!(state.scene_rasters.len() <= MAX_RASTER_SCENE_ELEMENTS);
        assert!(
            busiest_display_primitives(
                &state.scene,
                &state.scene_rasters,
                &state.background,
                &state.background_rasters,
                &state.outputs
            ) <= MAX_SCENE_ELEMENTS
        );
        let state = type_passphrase(state, "right");
        let (_, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
        assert_eq!(
            action,
            DesktopAction::RespondSession {
                attempt: 0,
                prompt: 1,
                response: SessionResponse::copy_of("right").unwrap()
            }
        );
    }
    release_lock_cards();
    release_lock_forecast();
}
