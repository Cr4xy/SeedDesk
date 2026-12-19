//! What the lock screen carries besides its passphrase field, end to end on a
//! headless session: a published forecast drawn as the forecast card, and the
//! status cards other programs publish, read from the files a person's
//! earlier sessions left in their home.
//!
//! This is what the desktop VM layer's `services` case asserted over its
//! polkit lock: a forecast on disk drawn as a card on the curtain, an arrow
//! key walking its strip without lifting the curtain, an arbitrary program's
//! published card listed inside the lock screen of its display despite a
//! broken document and an unanswered pipe beside it, and the passphrase
//! still opening a screen that carries all of them. Here the files are seeded
//! before the session starts and stamped on the harness's wall clock, and the
//! card is read from the composition and the semantic UI inventory rather
//! than from a screendump's colours. The polkit prompt the VM case locked
//! over, and PAM, stay with it.

use super::*;
use std::os::unix::ffi::OsStrExt;

const CARDS: &str = ".local/state/seeddesk-lock-cards";
const CONTROL: [u8; 4] = [38, 38, 38, 255];
const CHOSEN: [u8; 4] = [44, 74, 50, 255];
const READ_AGO: Duration = Duration::from_secs(300);
const HOUR_SKIES: [&str; 5] = ["clear", "overcast", "rain", "snow", "thunderstorm"];
const DAY_SKIES: [&str; 3] = ["partly_cloudy", "rain", "clear"];

/// Builds a forecast card against `now` (epoch seconds) in UTC so written hours match drawn hours.
fn forecast(now: i64) -> Vec<u8> {
    let hour = now - now % 3_600;
    let midnight = now - now % 86_400;
    let read = now - i64::try_from(READ_AGO.as_secs()).expect("seconds");
    let ms = |seconds: i64| seconds * 1000;
    serde_json::to_vec(&serde_json::json!({
        "schema": 1,
        "title": "Sky",
        "content": {
            "kind": "forecast",
            "place": "Testheim",
            "stated_at_ms": ms(read),
            "utc_offset_seconds": 0,
            "now": { "at_ms": ms(now), "sky": "clear", "temperature_c": 18.5 },
            "observed": {
                "at_ms": ms(read), "sky": "clear", "temperature_c": 18.5, "feels_like_c": 17.0,
                "wind_kmh": 12.0, "wind_from_degrees": 280.0,
            },
            "hours": (0..8).map(|index: i64| serde_json::json!({
                "at_ms": ms(hour + index * 3_600),
                "sky": HOUR_SKIES[usize::try_from(index % 5).expect("an index")],
                "temperature_c": 18.5 - index as f64,
                "precipitation_chance_percent": index * 10,
                "precipitation_mm": index as f64 / 10.0,
            })).collect::<Vec<_>>(),
            "days": (0..3).map(|index: i64| serde_json::json!({
                "at_ms": ms(midnight + index * 86_400),
                "sky": DAY_SKIES[usize::try_from(index % 3).expect("an index")],
                "high_c": 21.0 - index as f64,
                "low_c": 11.0 - index as f64,
                "precipitation_mm": 1.5,
                "precipitation_chance_percent": 40.0,
            })).collect::<Vec<_>>(),
        },
    }))
    .expect("a forecast document")
}

fn published_card() -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "schema": 1,
        "title": "External fixture",
        "content": {
            "kind": "status",
            "rows": [
                { "label": "Status", "value": { "kind": "text", "text": "Published" } },
                { "label": "Countdown", "value": {
                    "kind": "countdown", "ends_at_ms": 0, "finished": "Finished" } },
            ],
        },
    }))
    .expect("a card document")
}

/// Where the harness's wall clock stands when a session starts, which is when
/// its seeded files are written: before the session's clock exists.
fn session_start_epoch() -> i64 {
    i64::try_from(crate::clock::HARNESS_WALL_START.as_secs()).expect("an epoch second")
}

/// How much of the composition is drawn in `rgba`, in scene units.
fn drawn(session: &HeadlessSession, rgba: [u8; 4]) -> i64 {
    session
        .runtime
        .wayland
        .desktop_scene
        .iter()
        .filter(|element| element.rgba == rgba)
        .map(|element| i64::from(element.rectangle.width) * i64::from(element.rectangle.height))
        .sum()
}

/// Verifies the lock screen displays forecast and published cards (arrow keys navigate the strip
/// without unlocking) alongside malformed JSON and an unanswered pipe, and still unlocks.
#[test]
fn a_locked_screen_carries_the_forecast_and_published_cards_and_still_opens() {
    seeddesk_test_seal::seal_test!();
    let start = HeadlessStart::default_display()
        .home_file_aged(
            format!("{CARDS}/org.example.sky-test.json"),
            forecast(session_start_epoch()),
            READ_AGO,
        )
        .home_file(
            format!("{CARDS}/org.example.lock-test.json"),
            published_card(),
        )
        .home_file(format!("{CARDS}/org.example.broken-test.json"), "{broken");
    let mut session = HeadlessSession::start_with(start);
    let pipe = session
        .directory()
        .join("home")
        .join(CARDS)
        .join("org.example.pipe-test.json");
    let name = std::ffi::CString::new(pipe.as_os_str().as_bytes()).expect("a path");
    // SAFETY: a valid NUL-terminated path.
    assert_eq!(
        unsafe { libc::mkfifo(name.as_ptr(), 0o600) },
        0,
        "make the pipe"
    );

    // The cards are read off the loop, and a locked screen takes up what was
    // read on the next tick of its clock.
    session.run_the_bar_clock();
    session.chord(&[keys::LEFT_META], keys::L);
    assert!(session.locked(), "Super+L did not lock the desktop");
    let status = "External fixture · Status: Published";
    let countdown = "External fixture · Countdown: Finished";
    let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
    let inventory = loop {
        let inventory = session.inventory();
        let listed = [status, countdown]
            .iter()
            .all(|label| !inventory.all(|node| node.label == *label).is_empty());
        if listed && drawn(&session, CONTROL) > 0 {
            break inventory;
        }
        assert!(
            !seeddesk_test_seal::hang_guard::passed(guard),
            "the lock screen never carried the forecast and the published card"
        );
        session.advance(Duration::from_secs(1));
    };
    let (_, card) = inventory.one(status, |node| node.label == status);
    let curtain = inventory.all(|node| node.role == "overlay" && node.label == "Lock screen");
    assert!(
        curtain
            .iter()
            .any(|(index, _)| inventory.descends_from(card, *index)),
        "the published card is not inside its display's lock screen"
    );

    // An arrow key the passphrase field has no use for walks the strip.
    let chosen = drawn(&session, CHOSEN);
    session.tap(keys::RIGHT);
    assert!(
        drawn(&session, CHOSEN) > chosen,
        "the arrow key did not choose an hour out of the forecast card's strip"
    );
    assert!(
        session.locked(),
        "working the forecast card lifted the curtain"
    );
    session.tap(keys::LEFT);

    session.unlock();
}

/// Every file a session is seeded with stands where the generation is told
/// the person's home and configuration are, stamped on the harness's wall
/// clock as long ago as it was seeded to be, never the machine's.
#[test]
fn seeded_files_stand_where_the_session_reads_them_stamped_on_its_own_clock() {
    seeddesk_test_seal::seal_test!();
    let session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .home_file_aged("notes/today.txt", "home", Duration::from_secs(90))
            .config_file("autostart/example.desktop", "config"),
    );
    let started = crate::clock::wall();
    assert_eq!(session.clock().elapsed(), Duration::ZERO);
    let home = session.directory().join("home/notes/today.txt");
    let config = session.directory().join("config/autostart/example.desktop");
    assert_eq!(fs::read(&home).expect("the seeded home file"), b"home");
    assert_eq!(
        fs::read(&config).expect("the seeded config file"),
        b"config"
    );
    let stamped = |path: &Path| {
        fs::metadata(path)
            .and_then(|file| file.modified())
            .expect("a stamp")
    };
    assert_eq!(stamped(&home), started - Duration::from_secs(90));
    assert_eq!(stamped(&config), started);
}
