//! A copied picture's declared conversion, through real Wayland data offers,
//! the registry, the converter's pipes and the broker's completion channel.

use super::probe::{Probe, ProbeIdentity};
use super::*;

const PICTURE: &str = "image/png";
const TEXT: &str = "application/x-seeddesk-picture-text";
const CONVERTER: &str = "text-from-picture";

fn start() -> HeadlessSession {
    HeadlessSession::start_with(
        HeadlessStart::default_display()
            .capture_logs()
            .application(launches::StandIn::converter(CONVERTER))
            .application(launches::StandIn::converter("alternative-converter")),
    )
}

fn picture(color: u8) -> Vec<u8> {
    crate::png::encode_rgba(80, 80, &[color; 80 * 80 * 4]).expect("encode a copied picture")
}

#[track_caller]
fn focus(session: &mut HeadlessSession, probe: &mut Probe, title: &str) {
    session.raise_and_click(probe, title);
}

fn copy(session: &mut HeadlessSession, source: &mut Probe, picture: &[u8]) {
    focus(session, source, "Copy");
    source.state.data.source_cancelled = false;
    let serial = source
        .last_press()
        .expect("the copying client received the press");
    source.set_selection(session, serial, PICTURE, picture);
    // A replacement legitimately canceled the previous source, not this one.
    source.state.data.source_cancelled = false;
    session.wait_for_clipboard_backup(source, "the broker to preserve this picture");
    assert!(
        !source.state.data.source_cancelled,
        "derived offers must leave the live source in control"
    );
}

fn assert_no_pending_conversion(session: &HeadlessSession) {
    assert!(
        session
            .runtime
            .wayland
            .pending_clipboard_conversions
            .is_empty()
            && session.runtime.clipboard_conversions.is_empty(),
        "a completed paste left another conversion pending or running"
    );
}

fn invocations(session: &HeadlessSession) -> Vec<serde_json::Value> {
    fs::read_to_string(converters::record_path(&session.runtime))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).expect("a recorded converter invocation"))
        .collect()
}

#[test]
fn a_picture_paste_converts_once_reuses_all_output_and_keeps_the_original_image() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut source = session.connect_as(ProbeIdentity::new("copy", 1));
    source.create_window(&mut session, "Copy", (500, 400), None);
    let mut target = session.connect_as(ProbeIdentity::new("paste", 2));
    target.create_window(&mut session, "Paste", (500, 400), None);
    let picture = picture(71);
    copy(&mut session, &mut source, &picture);
    focus(&mut session, &mut target, "Paste");
    let offered = &target
        .state
        .data
        .selection
        .as_ref()
        .expect("an offered picture")
        .1;
    assert_eq!(
        offered,
        &[PICTURE, TEXT],
        "a picture offers itself and only the explicit opt-in text conversion"
    );
    assert!(
        session
            .runtime
            .wayland
            .pending_clipboard_conversions
            .is_empty()
            && session.runtime.clipboard_conversions.is_empty()
            && invocations(&session).is_empty(),
        "offering a copy eagerly queued, started or finished its converter"
    );

    // The stand-in computes its answer from the actual bytes read on stdin.
    // Losing/truncating/replacing the source therefore cannot produce this text.
    let expected = format!("{}\n", crate::digest::hex(Sha256::digest(&picture))).into_bytes();
    let actual = target.paste_as(&mut session, TEXT, |_| {});
    assert_eq!(
        actual, expected,
        "the paste did not receive the complete conversion of this picture; started: {:?}; finished: {:?}; refused: {:?}",
        session.logged("clipboard_conversion_started"),
        session.logged("clipboard_conversion_finished"),
        session.logged("clipboard_conversion_unstartable")
    );
    let started = session.logged("clipboard_conversion_started");
    assert_eq!(
        started.len(),
        1,
        "the broker started exactly one conversion"
    );
    assert_eq!(started[0]["application_id"], CONVERTER);
    assert_eq!(started[0]["source_mime_type"], PICTURE);
    assert_eq!(started[0]["target_mime_type"], TEXT);
    let finished = session.logged("clipboard_conversion_finished");
    assert_eq!(
        finished.len(),
        1,
        "the broker completed exactly one conversion"
    );
    assert_eq!(finished[0]["outcome"], "converted");
    assert_eq!(finished[0]["bytes"], serde_json::json!(actual.len()));
    // write_clipboard_payload closes the pipe before logging clipboard_paste_served, so EOF
    // precedes the log.
    session.wait_for("the first paste's worker completion report", |session| {
        !session.logged("clipboard_paste_served").is_empty()
    });
    let served = session.logged("clipboard_paste_served");
    assert_eq!(served.len(), 1);
    assert_eq!(served[0]["mime_type"], TEXT);
    assert_eq!(served[0]["bytes"], serde_json::json!(actual.len()));
    let runs = invocations(&session);
    assert_eq!(
        runs.len(),
        1,
        "the first paste did not run exactly one converter"
    );
    assert_eq!(runs[0]["application"], CONVERTER);
    assert_eq!(runs[0]["parameters"], serde_json::json!({}));
    assert_eq!(
        runs[0]["input"],
        serde_json::json!(picture),
        "the converter read different source bytes"
    );
    assert_no_pending_conversion(&session);

    assert_eq!(
        target.paste_as(&mut session, TEXT, |_| {}),
        expected,
        "a second paste did not reuse the complete first reading"
    );
    assert_no_pending_conversion(&session);
    assert_eq!(
        invocations(&session),
        runs,
        "a second paste reran the converter"
    );
    assert_eq!(
        target.paste_as(&mut session, PICTURE, |session| session
            .roundtrip(&mut source)),
        picture,
        "the text conversion replaced or damaged the original image"
    );
    assert_no_pending_conversion(&session);
    assert_eq!(
        invocations(&session),
        runs,
        "pasting the held image ran a conversion"
    );

    // A later copy owns a fresh cache; pasting it must read its own bytes.
    let replacement = self::picture(149);
    copy(&mut session, &mut source, &replacement);
    focus(&mut session, &mut target, "Paste");
    let expected = format!("{}\n", crate::digest::hex(Sha256::digest(&replacement))).into_bytes();
    assert_eq!(
        target.paste_as(&mut session, TEXT, |_| {}),
        expected,
        "a new picture reused the preceding copy's text"
    );
    let runs = invocations(&session);
    assert_eq!(runs.len(), 2, "each picture is read once");
    assert_eq!(runs[1]["input"], serde_json::json!(replacement));
}

#[test]
fn a_live_conversion_proxy_forwards_private_formats_and_honors_explicit_clear() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut source = session.connect();
    source.create_window(&mut session, "Copy", (500, 400), None);
    let mut target = session.connect();
    target.create_window(&mut session, "Paste", (500, 400), None);
    focus(&mut session, &mut source, "Copy");
    let serial = source.last_press().unwrap();
    let bytes = picture(33);
    source.set_selection_types(
        &mut session,
        serial,
        &[PICTURE, "application/x-private-editor"],
        &bytes,
    );
    session.wait_for_clipboard_backup(&mut source, "the proxy backed by this copy");
    assert!(!source.state.data.source_cancelled);
    assert_eq!(source.state.data.source_requests, [PICTURE]);
    focus(&mut session, &mut target, "Paste");
    let offered = &target.state.data.selection.as_ref().unwrap().1;
    assert!(
        offered.contains(&TEXT.to_owned())
            && offered.contains(&"application/x-private-editor".to_owned())
    );
    assert_eq!(
        target.paste_as(&mut session, "application/x-private-editor", |s| s
            .roundtrip(&mut source)),
        bytes
    );
    assert_eq!(
        source.state.data.source_requests,
        [PICTURE, "application/x-private-editor"]
    );
    assert!(
        invocations(&session).is_empty(),
        "a natural request started a converter"
    );
    focus(&mut session, &mut source, "Copy");
    source.extra_data_device(3).set_selection(None, serial);
    session.roundtrip(&mut source);
    assert!(session.runtime.wayland.clipboard_offer.is_none());
    assert!(!session.runtime.wayland.clipboard_backup_ready());
    source.latest_data_source().destroy();
    session.roundtrip(&mut source);
    assert!(
        session.runtime.wayland.clipboard_offer.is_none(),
        "a cleared proxy revived its backup"
    );
}

#[test]
fn live_bmp_and_jpeg_offers_keep_their_declared_on_demand_conversion() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut source = session.connect();
    source.create_window(&mut session, "Copy", (500, 400), None);
    let mut target = session.connect();
    target.create_window(&mut session, "Paste", (500, 400), None);
    // The controlled converter hashes input rather than decoding an image.
    // This proves real offer/selection/converter wiring for each existing MIME,
    // independently of image codec correctness.
    for mime in ["image/bmp", "image/jpeg"] {
        focus(&mut session, &mut source, "Copy");
        let serial = source.last_press().unwrap();
        let bytes = format!("controlled {mime} source bytes").into_bytes();
        source.set_selection(&mut session, serial, mime, &bytes);
        source.state.data.source_cancelled = false;
        session.wait_for_clipboard_backup(&mut source, "this image source's backup");
        assert!(!source.state.data.source_cancelled);
        let before = invocations(&session).len();
        focus(&mut session, &mut target, "Paste");
        assert_eq!(
            invocations(&session).len(),
            before,
            "offering started the conversion"
        );
        let expected = format!("{}\n", crate::digest::hex(Sha256::digest(&bytes))).into_bytes();
        assert_eq!(target.paste_as(&mut session, TEXT, |_| {}), expected);
        assert_eq!(invocations(&session).len(), before + 1);
        assert_eq!(
            target.paste_as(&mut session, mime, |s| s.roundtrip(&mut source)),
            bytes
        );
    }
}
