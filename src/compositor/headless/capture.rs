//! The real broker's capture checks around the explicitly owned virtual source.

use super::*;

fn content(region: Rect) -> [ClipboardContent; 1] {
    [ClipboardContent {
        mime_types: vec!["image/png".to_owned()],
        source: ClipboardSource::DesktopRegion {
            region,
            format: ClipboardImageFormat::Png,
        },
    }]
}

#[test]
fn a_virtual_capture_is_opt_in_and_a_broker_without_the_harness_still_requires_kms() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 640, 480)]);
    let contents = content(session.layout()[0]);
    let error = session
        .runtime
        .take_clipboard_selection(&contents, false)
        .expect_err("virtual displays alone must not become a capture source");
    assert!(error.to_string().contains("no display shows"), "{error:#}");
    session.enable_virtual_capture();
    session
        .runtime
        .take_clipboard_selection(&contents, false)
        .expect("the owned capture source");
    let harness = session.runtime.application_session.harness.take();
    let error = session
        .runtime
        .take_clipboard_selection(&contents, false)
        .expect_err("a broker without the harness must require a real rendering device");
    session.runtime.application_session.harness = harness;
    assert!(error.to_string().contains("no display shows"), "{error:#}");
}

#[test]
fn the_virtual_source_keeps_real_privacy_and_output_admission_checks() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 640, 480)]);
    session.enable_virtual_capture();
    let region = session.layout()[0];
    session
        .runtime
        .take_clipboard_selection(&content(region), false)
        .expect("a visible region");
    let outside = Rect {
        x: region.right() + 1,
        y: 0,
        width: 80,
        height: 60,
    };
    let error = session
        .runtime
        .take_clipboard_selection(&content(outside), false)
        .expect_err("a source outside every display must be refused");
    assert!(error.to_string().contains("no display shows"), "{error:#}");
    session.chord(&[keys::LEFT_META], keys::L);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    let error = session
        .runtime
        .take_clipboard_selection(&content(region), false)
        .expect_err("the virtual source must never read through the lock curtain");
    assert!(error.to_string().contains("exclusive shell"), "{error:#}");
}

#[test]
fn local_stream_capture_continues_through_a_question_and_refuses_protection_and_lock() {
    seeddesk_test_seal::seal_test!();
    use super::private_bus::launch_terminal;
    use super::reload_services::policy_call;

    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 640, 480)])
            .application(launches::StandIn::seedterm()),
    );
    session.enable_virtual_capture();
    let launch = launch_terminal(&mut session);
    let question = policy_call(
        &mut session,
        &launch,
        serde_json::json!({
            "operation": "screenshot",
            "request_handle": "/org/freedesktop/portal/desktop/request/1_2/shot",
            "interactive": true,
            "target": 1
        }),
    );
    assert!(!question.answered());
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    assert!(!session.runtime.wayland.desktop_appearance.lock_screen);

    let source = DesktopCaptureSource::Monitor {
        display: "Virtual-1".to_owned(),
        region: session.layout()[0],
    };
    session
        .runtime
        .test_stream_capture_pixels(&source)
        .expect("a consent question must not refuse local recording frames");

    session.runtime.wayland.desktop_power.lock_required = true;
    let error = session
        .runtime
        .test_stream_capture_pixels(&source)
        .err()
        .expect("broker protection must refuse local capture frames");
    assert!(error.to_string().contains("exclusive shell"), "{error:#}");
    session.runtime.wayland.desktop_power.lock_required = false;

    session.chord(&[keys::LEFT_META], keys::L);
    assert!(session.runtime.wayland.desktop_appearance.lock_screen);
    let error = session
        .runtime
        .test_stream_capture_pixels(&source)
        .err()
        .expect("locking must refuse local capture frames");
    assert!(error.to_string().contains("exclusive shell"), "{error:#}");
}

fn held_selection(session: &HeadlessSession) -> Arc<BTreeMap<String, Arc<ClipboardPayload>>> {
    let selected = current_data_device_selection_userdata(&session.runtime.wayland.seat).unwrap();
    let ClipboardSelection::Composed(contents) = &*selected else {
        panic!("not held by the compositor")
    };
    contents.clone()
}
fn text(text: &str) -> [ClipboardContent; 1] {
    [ClipboardContent {
        mime_types: vec!["text/plain".into()],
        source: ClipboardSource::Text { text: text.into() },
    }]
}
fn finish_encoding(session: &mut HeadlessSession, failure: Option<&str>) {
    session.runtime.capture_encoder.complete_manually(failure);
    session.settle();
}
#[test]
fn pending_picture_encoding_keeps_a_mixed_selection_atomic_and_preserves_aliases() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 640, 480)]).capture_logs(),
    );
    session.enable_virtual_capture();
    session.runtime.capture_encoder.manual = true;
    let mut old_text = text("old");
    old_text[0].mime_types = vec![
        "text/plain".into(),
        "application/x-z-alias".into(),
        "application/x-a-alias".into(),
    ];
    session
        .runtime
        .take_clipboard_selection(&old_text, false)
        .unwrap();
    assert_eq!(
        &session
            .runtime
            .wayland
            .clipboard_offer
            .as_ref()
            .unwrap()
            .mime_types[..3],
        old_text[0].mime_types
    );

    let old = held_selection(&session);
    let revision = session.runtime.wayland.clipboard_revision;
    let region = session.layout()[0];
    let mut image = content(region)[0].clone();
    image.mime_types.push("application/x-png-alias".into());
    let mixed = [text("new")[0].clone(), image];
    session
        .runtime
        .take_clipboard_selection(&mixed, false)
        .unwrap();
    assert!(Arc::ptr_eq(&held_selection(&session), &old));
    assert_eq!(session.runtime.wayland.clipboard_revision, revision);
    assert!(
        session.logged("clipboard_capture").is_empty(),
        "readback alone is not a completed copy"
    );
    // The loop answers input while the encoder is explicitly held.
    session.tap(keys::LEFT_META);
    session.tap(keys::ESCAPE);
    finish_encoding(&mut session, None);
    let new = held_selection(&session);
    let expected = mixed
        .iter()
        .flat_map(|content| content.mime_types.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        &session
            .runtime
            .wayland
            .clipboard_offer
            .as_ref()
            .unwrap()
            .mime_types[..expected.len()],
        expected
    );
    assert_eq!(new["text/plain"].prefix(10).unwrap(), b"new");
    assert!(Arc::ptr_eq(
        &new["image/png"],
        &new["application/x-png-alias"]
    ));
    let png = new["image/png"]
        .prefix(usize::try_from(new["image/png"].len()).unwrap())
        .unwrap();
    let captures = session.logged("clipboard_capture");
    assert_eq!(captures.len(), 1, "aliases share one capture receipt");
    assert_eq!(captures[0]["bytes"], png.len());
    assert_eq!(captures[0]["width"], 640);
    assert_eq!(captures[0]["height"], 480);
    let image = seeddesk_core::icon::decode_png(&png).unwrap();
    assert_eq!((image.width, image.height), (640, 480));
    assert!(image
        .pixels
        .iter()
        .all(|pixel| *pixel == [31, 67, 113, 255])); // theme-ratchet: content
    assert_eq!(session.runtime.wayland.clipboard_revision, revision + 1);
    session
        .runtime
        .take_clipboard_selection(&mixed, false)
        .unwrap();
    finish_encoding(&mut session, Some("injected encoding failure"));
    assert!(Arc::ptr_eq(&held_selection(&session), &new));
    assert_eq!(
        session.logged("clipboard_capture").len(),
        1,
        "failed copies report no completion"
    );
    let invalid = [
        text("must not publish")[0].clone(),
        content(Rect {
            x: 10000,
            y: 10000,
            width: 20,
            height: 20,
        })[0]
            .clone(),
    ];
    assert!(session
        .runtime
        .take_clipboard_selection(&invalid, false)
        .is_err());
    assert!(Arc::ptr_eq(&held_selection(&session), &new));
    assert_eq!(
        session.logged("clipboard_capture").len(),
        1,
        "failed copies report no completion"
    );
}
#[test]
fn newer_copies_replace_only_the_pending_job_and_obsolete_results_never_publish() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 640, 480)]).capture_logs(),
    );
    session.enable_virtual_capture();
    session.runtime.capture_encoder.manual = true;
    session
        .runtime
        .take_clipboard_selection(&text("original"), false)
        .unwrap();
    let original = held_selection(&session);
    let region = session.layout()[0];
    let mixed = |word: &str| [text(word)[0].clone(), content(region)[0].clone()];
    session
        .runtime
        .take_clipboard_selection(&mixed("first"), false)
        .unwrap();
    session
        .runtime
        .take_clipboard_selection(&mixed("second"), false)
        .unwrap();
    session
        .runtime
        .take_clipboard_selection(&mixed("newest"), false)
        .unwrap();
    finish_encoding(&mut session, None);
    assert!(Arc::ptr_eq(&held_selection(&session), &original));
    assert!(
        session.logged("clipboard_capture").is_empty(),
        "an obsolete encoding reports no completed copy"
    );
    assert!(session.runtime.capture_encoder.pending.is_none());
    assert!(session.runtime.capture_encoder.occupied());
    finish_encoding(&mut session, None);
    assert_eq!(
        held_selection(&session)["text/plain"].prefix(10).unwrap(),
        b"newest"
    );
    assert_eq!(session.logged("clipboard_capture").len(), 1);
    session
        .runtime
        .take_clipboard_selection(&mixed("obsolete"), false)
        .unwrap();
    session
        .runtime
        .take_clipboard_selection(&text("immediate"), false)
        .unwrap();
    finish_encoding(&mut session, None);
    assert_eq!(
        held_selection(&session)["text/plain"].prefix(20).unwrap(),
        b"immediate"
    );
    assert_eq!(
        session.logged("clipboard_capture").len(),
        1,
        "a superseded image reports no completion"
    );
}
#[test]
fn native_ownership_and_its_late_preservation_do_not_displace_a_newer_screenshot() {
    seeddesk_test_seal::seal_test!();
    use super::probe::*;
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 800, 600)]);
    session.enable_virtual_capture();
    session.runtime.capture_encoder.manual = true;
    let mut client = session.connect();
    client.create_window(&mut session, "Copy source", (100, 80), None);
    let rect = session.client_rectangle(session.window_id("Copy source"));
    session.click(middle(rect));
    session.roundtrip(&mut client);
    client.withhold_copies();
    let region = session.layout()[0];
    session
        .runtime
        .take_clipboard_selection(&content(region), false)
        .unwrap();
    client.set_selection(
        &mut session,
        client.last_press().unwrap(),
        "text/plain",
        b"native",
    );
    let revision = session.runtime.wayland.clipboard_revision;
    let intent = session.runtime.wayland.clipboard_intent;
    finish_encoding(&mut session, None);
    assert_eq!(
        session.runtime.wayland.clipboard_revision, revision,
        "native copy supersedes old encoder"
    );
    session
        .runtime
        .take_clipboard_selection(
            &[
                text("new screenshot")[0].clone(),
                content(region)[0].clone(),
            ],
            false,
        )
        .unwrap();
    session
        .runtime
        .finish_clipboard_capture(FinishedClipboardCapture {
            revision,
            intent,
            result: Ok(vec![(
                "text/plain".into(),
                ClipboardPayload::from(b"native".to_vec()),
            )]),
        });
    assert_eq!(
        session.runtime.wayland.clipboard_revision, revision,
        "preservation is a backup of the live copy, not a new selection"
    );
    assert!(session.runtime.wayland.clipboard_backup_ready());
    session.roundtrip(&mut client);
    assert!(!client.state.data.source_cancelled);
    // The pending picture leaves the source in control. Closing that source
    // activates only its own completed backup, without replacing the picture.
    client.disconnect(&mut session);
    assert_eq!(
        held_selection(&session)["text/plain"].prefix(50).unwrap(),
        b"native"
    );
    finish_encoding(&mut session, None);
    assert_eq!(session.runtime.wayland.clipboard_revision, revision + 1);
    session
        .runtime
        .finish_clipboard_capture(FinishedClipboardCapture {
            revision,
            intent,
            result: Ok(vec![(
                "text/plain".into(),
                ClipboardPayload::from(b"late native".to_vec()),
            )]),
        });
    assert_eq!(
        held_selection(&session)["text/plain"].prefix(50).unwrap(),
        b"new screenshot"
    );
}

#[test]
fn a_failed_picture_readback_keeps_the_served_clients_preservation_alive() {
    seeddesk_test_seal::seal_test!();
    use super::probe::middle;
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 800, 600)]);
    let mut source = session.connect();
    source.create_window(&mut session, "Preserved copy source", (300, 200), None);
    let rect = session.client_rectangle(session.window_id("Preserved copy source"));
    session.click(middle(rect));
    session.roundtrip(&mut source);
    source.withhold_copies();
    source.set_selection(
        &mut session,
        source.last_press().unwrap(),
        "text/plain",
        b"the served copy",
    );
    session.wait_for("the source capture to be held", |session| {
        session.roundtrip(&mut source);
        source.withheld_copies() > 0
    });
    let intent = session.runtime.wayland.clipboard_intent;
    // Virtual outputs without virtual readback exercise the real readback refusal.
    let region = session.layout()[0];
    assert!(session
        .runtime
        .take_clipboard_selection(&content(region), false)
        .is_err());
    assert_eq!(session.runtime.wayland.clipboard_intent, intent);
    source.answer_withheld_copies();
    session.wait_for_clipboard_backup(&mut source, "the still-current native copy to be preserved");
    assert_eq!(session.runtime.wayland.clipboard_intent, intent);
    assert!(!source.state.data.source_cancelled);
    source.disconnect(&mut session);
    let (mut reader, _) = session.open_window("Preserved copy recipient", (300, 200));
    session.click_window_titled("Preserved copy recipient");
    session.roundtrip(&mut reader);
    assert_eq!(
        reader.paste_as(&mut session, "text/plain", |_| {}),
        b"the served copy"
    );
}

/// Chrome a shared window is captured with is a list of premultiplied solids
/// like every other: one brighter than its alpha is refused.
#[test]
fn capture_chrome_brighter_than_its_alpha_is_refused() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_software("Virtual-1", 800, 600);
    let (_client, _) = session.open_window("Shared with chrome", (320, 240));
    let id = session.window_id("Shared with chrome");
    // The whole window, its title bar with it: what a shared window is.
    let region = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|window| window.id == id)
        .unwrap()
        .rectangle;
    let mut capture = |rgba| {
        let chrome = [crate::desktop_protocol::SolidSceneElement {
            rectangle: crate::desktop_protocol::SceneRect::from_logical(Rect {
                width: 10,
                height: 10,
                ..region
            }),
            rgba,
            pointer_opaque: false,
        }];
        session
            .runtime
            .application_window_capture_pixels(id, region, &chrome)
            .map(drop)
    };
    capture([128; 4]).expect("a colour at its alpha is drawn");
    let error = capture([129, 0, 0, 128]).expect_err("a channel above alpha is refused");
    assert!(
        format!("{error:#}").contains("not premultiplied"),
        "{error:#}"
    );
}

#[test]
fn a_live_window_capture_fits_resizes_and_hidden_callbacks_end_with_the_exact_share() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_software("Virtual-1", 800, 600);
    let (mut client, window) = session.open_window("Shared producer", (320, 240));
    let other = client.create_window(&mut session, "Unshared producer", (160, 120), None);
    let id = session.window_id("Shared producer");
    let initial = session.client_rectangle(id);
    let source = DesktopCaptureSource::Window {
        window: id,
        region: initial,
        include_popups: false,
        chrome: Vec::new(),
    };
    client.draw_solid(&mut session, window, [230, 20, 20, 255]); // theme-ratchet: content
    let first = session.runtime.test_stream_capture_pixels(&source).unwrap();
    assert_eq!(
        (first.width, first.height),
        (initial.width as u32, initial.height as u32)
    );
    assert_eq!(&first.pixels[..4], &[230, 20, 20, 255]);
    client.maximize(&mut session, window);
    client.draw_solid(&mut session, window, [20, 230, 20, 255]); // theme-ratchet: content
    let live = session.client_rectangle(id);
    assert_ne!((live.width, live.height), (initial.width, initial.height));
    let resized = session.runtime.test_stream_capture_pixels(&source).unwrap();
    assert_eq!((resized.width, resized.height), (first.width, first.height));
    let picture =
        capture_canvas_picture((live.width, live.height), (initial.width, initial.height));
    let middle = ((initial.height / 2 * initial.width + initial.width / 2) * 4) as usize;
    assert_eq!(&resized.pixels[middle..middle + 4], &[20, 230, 20, 255]);
    if picture.y > 0 || picture.x > 0 {
        assert_eq!(&resized.pixels[..4], &[0, 0, 0, 255]);
    }

    let mut stream = super::super::service_tests::paced_stream(30);
    stream.source = source.clone();
    let (frames, _receiver) = mpsc::sync_channel(1);
    stream.frames_out = Some(frames);
    session.runtime.capture_streams.push(stream);
    client.minimize(&mut session, window);
    client.minimize(&mut session, other);
    assert!(!session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|record| record.id == id)
        .unwrap()
        .presented());
    client.request_frame(&mut session, window);
    client.request_frame(&mut session, other);
    let shared_before = client.state.windows[window].frames_done;
    let other_before = client.state.windows[other].frames_done;
    session.runtime.present_virtual_frame_callbacks();
    session.roundtrip(&mut client);
    assert_eq!(client.state.windows[window].frames_done, shared_before + 1);
    assert_eq!(client.state.windows[other].frames_done, other_before);
    session.runtime.stop_desktop_capture(1);
    client.request_frame(&mut session, window);
    let stopped = client.state.windows[window].frames_done;
    session.runtime.present_virtual_frame_callbacks();
    session.roundtrip(&mut client);
    assert_eq!(client.state.windows[window].frames_done, stopped);
    client.close_window(&mut session, window);
    assert!(session.runtime.test_stream_capture_pixels(&source).is_err());
}

#[test]
fn a_monitor_capture_keeps_its_canvas_through_reconfiguration_but_retires_its_output() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 640, 480)]);
    session.enable_virtual_capture();
    let source = DesktopCaptureSource::Monitor {
        display: "Virtual-1".into(),
        region: session.layout()[0],
    };
    let initial = session.runtime.test_stream_capture_pixels(&source).unwrap();
    let surface = session.runtime.virtual_outputs.values_mut().next().unwrap();
    let approved = surface.output.clone();
    surface.rectangle = Rect {
        x: 50,
        y: 20,
        width: 480,
        height: 640,
    };
    surface.scale_percent = 150;
    let resized = session.runtime.test_stream_capture_pixels(&source).unwrap();
    assert_eq!(
        (resized.width, resized.height),
        (initial.width, initial.height)
    );
    let mut stream = super::super::service_tests::paced_stream(30);
    stream.source = source;
    stream.monitor_output = Some(approved);
    let (frames, _receiver) = mpsc::sync_channel(1);
    stream.frames_out = Some(frames);
    session.runtime.capture_streams.push(stream);
    session
        .runtime
        .virtual_outputs
        .values_mut()
        .next()
        .unwrap()
        .output = Output::new(
        "Virtual-1".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: smithay::output::Subpixel::Unknown,
            make: "fixture".into(),
            model: "replacement".into(),
        },
    );
    assert!(matches!(
        session.runtime.advance_desktop_capture(1),
        TimeoutAction::Drop
    ));
    assert!(
        session.runtime.capture_streams[0].frames_out.is_none(),
        "the same connector name cannot grant a replacement monitor consent"
    );
}
