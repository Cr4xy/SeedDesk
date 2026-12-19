//! Snipping policy across the real generation, broker and clipboard. The VM
//! retains the actual frozen/veiled pixels, cursor damage and KMS readback;
//! these tests own only deterministic marker pixels at the readback boundary.

use super::probe::*;
use super::*;

const PRINT: u32 = 99;
const SCREEN: u32 = 4;
const ALL_DISPLAYS: u32 = 5;
const PICTURE: u32 = 6;
const VIDEO: u32 = 7;
const ESCAPE: u32 = 1;
const ORIGINAL: [u8; 4] = [21, 65, 109, 255];
const LATER: [u8; 4] = [151, 37, 81, 255];

struct SnippingDesk {
    session: HeadlessSession,
    recipient: Probe,
}

impl SnippingDesk {
    fn start() -> Self {
        Self::start_with(|start| start)
    }

    fn start_with(prepare: impl FnOnce(HeadlessStart) -> HeadlessStart) -> Self {
        let mut session = HeadlessSession::start_with(prepare(
            HeadlessStart::new(&[
                VirtualDisplay::new("Virtual-1", 1280, 800),
                VirtualDisplay::new("Virtual-2", 1024, 768),
            ])
            .capture_logs(),
        ));
        session.enable_virtual_capture();
        session.set_capture_color(ORIGINAL);
        let mut recipient = session.connect();
        recipient.create_window(&mut session, "Capture recipient", (320, 240), None);
        Self { session, recipient }
    }

    fn open(&mut self) -> HeldDesktopFrame {
        self.session.tap(PRINT);
        let held = self
            .session
            .runtime
            .wayland
            .desktop_appearance
            .held_desktop_frame
            .expect("Print must positively open a held snipping frame");
        assert!(held.presented, "Picture presents the Print-time desktop");
        assert_eq!(
            self.session.runtime.held_desktop.as_ref().unwrap().frame,
            held.frame
        );
        held
    }

    fn image(&mut self) -> Vec<u8> {
        // The taken picture is saved from the same held frame, which is then
        // released along with its one-response crop slot before the
        // resulting selection is read.
        let saved = (!self.session.generation_state()["picture_save"].is_null())
            .then(|| self.session.save_taken_picture());
        assert!(self
            .session
            .runtime
            .wayland
            .desktop_appearance
            .held_desktop_frame
            .is_none());
        assert!(
            self.session.runtime.held_desktop.is_none(),
            "the taken snip retained its frame"
        );
        assert!(
            self.session.runtime.retired_held_desktop.is_none(),
            "the completed crop retained its retirement slot"
        );
        self.session.raise("Capture recipient");
        self.session.roundtrip(&mut self.recipient);
        let image = self
            .recipient
            .paste_as(&mut self.session, "image/png", |_| {});
        let captures = self.session.logged("clipboard_capture");
        let completed = captures.last().expect("a completed copied picture");
        assert_eq!(
            completed["bytes"],
            image.len(),
            "the copy receipt counts the encoded PNG, not readback pixels"
        );
        if let Some(saved) = saved {
            assert_eq!(
                saved, image,
                "the saved file and the clipboard hold the same picture"
            );
        }
        image
    }

    fn confirm(&mut self, mode: u32) -> Vec<u8> {
        self.session.tap(mode);
        self.session.tap(keys::ENTER);
        self.image()
    }
}

fn dimensions(bytes: &[u8]) -> (u32, u32) {
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "the selection is a PNG");
    (
        u32::from_be_bytes(bytes[16..20].try_into().unwrap()),
        u32::from_be_bytes(bytes[20..24].try_into().unwrap()),
    )
}

#[test]
fn print_holds_every_output_and_picture_video_picture_keeps_the_same_owned_frame() {
    seeddesk_test_seal::seal_test!();
    let mut desk = SnippingDesk::start();
    desk.session
        .move_pointer(crate::model::Point { x: 80.0, y: 80.0 });
    let held = desk.open();
    let pixels = desk.session.runtime.held_desktop.as_ref().unwrap();
    let revision = pixels.revision;
    let rasters = pixels.rasters.clone();
    assert_eq!(rasters.len(), 2, "Print holds every connected output");
    assert_eq!(
        (rasters[0].image.width, rasters[0].image.height),
        (1280, 800)
    );
    assert_eq!(
        (rasters[1].image.width, rasters[1].image.height),
        (1024, 768)
    );
    desk.session.set_capture_color(LATER);
    desk.session.advance(Duration::from_secs(5));
    desk.session
        .move_pointer(crate::model::Point { x: 240.0, y: 140.0 });
    for (mode, presented) in [(VIDEO, false), (PICTURE, true)] {
        desk.session.tap(mode);
        assert_eq!(
            desk.session
                .runtime
                .wayland
                .desktop_appearance
                .held_desktop_frame,
            Some(HeldDesktopFrame {
                frame: held.frame,
                presented
            })
        );
        let retained = desk.session.runtime.held_desktop.as_ref().unwrap();
        assert_eq!(
            retained.revision, revision,
            "changing modes must not recapture"
        );
        for (before, after) in rasters.iter().zip(&retained.rasters) {
            assert!(
                Arc::ptr_eq(&before.image, &after.image),
                "changing modes replaced owned pixels"
            );
        }
    }
    let image = desk.confirm(SCREEN);
    let expected = png::encode_rgba(1280, 800, &ORIGINAL.repeat(1280 * 800)).unwrap();
    assert_eq!(
        image, expected,
        "the clipboard must contain the original Print-time frame"
    );
    let captures = desk.session.logged("clipboard_capture");
    assert_eq!(captures.len(), 1);
    assert_eq!(captures[0]["held_frame"], held.frame);
    assert_eq!(captures[0]["output"], "Virtual-1");
    assert_eq!(captures[0]["displays"], 1);
}

#[test]
fn snips_copy_all_displays_or_the_exact_display_under_the_pointer() {
    seeddesk_test_seal::seal_test!();
    let mut desk = SnippingDesk::start();
    desk.open();
    let all = desk.confirm(ALL_DISPLAYS);
    assert_eq!(
        dimensions(&all),
        (2304, 800),
        "all displays use the whole desktop rectangle"
    );
    let first = desk.session.logged("clipboard_capture");
    assert_eq!(first.len(), 1);
    assert_eq!(first[0]["output"], "desktop");
    assert_eq!(first[0]["displays"], 2);
    let baseline = first.len();
    desk.session.move_pointer(crate::model::Point {
        x: 1400.0,
        y: 100.0,
    });
    let held = desk.open();
    let second = desk.confirm(SCREEN);
    assert_eq!(
        dimensions(&second),
        (1024, 768),
        "Screen selects the pointed display, not the primary"
    );
    let captures = desk.session.logged("clipboard_capture");
    assert_eq!(captures.len(), baseline + 1);
    assert_eq!(captures[baseline]["held_frame"], held.frame);
    assert_eq!(captures[baseline]["output"], "Virtual-2");
    assert_eq!(captures[baseline]["displays"], 1);
}

#[test]
fn a_drag_copies_its_exact_rectangle_and_cancel_releases_pixels_without_replacing_the_copy() {
    seeddesk_test_seal::seal_test!();
    let mut desk = SnippingDesk::start();
    let from = crate::model::Point { x: 100.0, y: 120.0 };
    let to = crate::model::Point {
        x: 1440.0,
        y: 420.0,
    };
    desk.session.move_pointer(from);
    let held = desk.open();
    desk.session.button(true);
    desk.session.move_pointer(to);
    desk.session.button(false);
    let image = desk.image();
    assert_eq!(
        dimensions(&image),
        (1340, 300),
        "the release copies the dragged region across the seam"
    );
    assert_eq!(
        image,
        png::encode_rgba(1340, 300, &ORIGINAL.repeat(1340 * 300)).unwrap()
    );
    let captures = desk.session.logged("clipboard_capture");
    assert_eq!(captures.len(), 1);
    assert_eq!(captures[0]["held_frame"], held.frame);
    assert_eq!(captures[0]["displays"], 2);
    let baseline = captures.len();
    desk.session.set_capture_color(LATER);
    let cancelled = desk.open();
    assert_ne!(cancelled.frame, held.frame, "a new Print owns a new frame");
    desk.session.tap(ESCAPE);
    // image() synchronizes a fresh Wayland roundtrip and reads positive EOF;
    // these absences follow the completed cancellation, never a sleep.
    assert_eq!(
        desk.image(),
        image,
        "Escape replaced the previous clipboard selection"
    );
    assert_eq!(
        desk.session.logged("clipboard_capture").len(),
        baseline,
        "Escape took another snip"
    );
}

/// What `probe` was told of the pointer since its events were last forgotten,
/// other than the hand's own motion: where the pointer stands, its arriving,
/// leaving and buttons, and whether the program holds it.
fn pointer_news(probe: &Probe) -> Vec<ProbeEvent> {
    probe
        .state
        .events
        .iter()
        .filter(|event| {
            matches!(
                event,
                ProbeEvent::PointerAt { .. }
                    | ProbeEvent::PointerEnter { .. }
                    | ProbeEvent::PointerLeave { .. }
                    | ProbeEvent::Button { .. }
                    | ProbeEvent::Scroll { .. }
                    | ProbeEvent::PointerLocked
                    | ProbeEvent::PointerUnlocked
            )
        })
        .cloned()
        .collect()
}

fn hand_travel(probe: &Probe) -> (f64, f64) {
    probe
        .relative_motions()
        .into_iter()
        .fold((0.0, 0.0), |sum, (dx, dy, _, _)| (sum.0 + dx, sum.1 + dy))
}

/// While Print borrows a locked/hidden pointer so the user can drag a capture region, the client
/// receives zero unlock, motion, or position events; afterwards the pointer is restored to the
/// client's exact held position.
#[test]
fn the_snipping_tool_borrows_a_held_pointer_and_gives_it_back_where_it_was_held() {
    seeddesk_test_seal::seal_test!();
    let mut desk = SnippingDesk::start();
    let mut game = desk.session.connect_as(ProbeIdentity::new("game", 1));
    let window = game.create_window(&mut desk.session, "Game", (800, 600), None);
    let rectangle = desk
        .session
        .client_rectangle(desk.session.window_id("Game"));
    // Near the game's corner: the paste recipient stands over the middle of
    // the same display.
    desk.session.click(crate::model::Point {
        x: f64::from(rectangle.x) + 100.0,
        y: f64::from(rectangle.y) + 100.0,
    });
    desk.session.roundtrip(&mut game);
    let serial = game.enter_serial(window).unwrap_or_else(|| {
        panic!(
            "the pointer never arrived on the game at {:?} over {rectangle:?}; windows {:?}; \
             the game was told {:?}",
            desk.session.runtime.wayland.physical_pointer.position(),
            desk.session
                .runtime
                .wayland
                .windows
                .iter()
                .map(|window| (window.id, window.client_rectangle(), window.presented()))
                .collect::<Vec<_>>(),
            game.state.events,
        )
    });
    game.hide_cursor(&mut desk.session, serial);
    game.lock_pointer(&mut desk.session, window);
    desk.session.settle();
    desk.session.roundtrip(&mut game);
    assert!(
        game.state.events.contains(&ProbeEvent::PointerLocked),
        "the desktop never let the game hold the pointer"
    );
    let pointer = |session: &HeadlessSession| session.runtime.wayland.physical_pointer.position();
    let held = pointer(&desk.session);
    desk.session.move_pointer_by(50.0, 40.0);
    assert_eq!(
        pointer(&desk.session),
        held,
        "the game's hold let the pointer move"
    );
    assert_eq!(
        desk.session.runtime.wayland.pointer_cursor,
        PointerCursor::Hidden,
        "the game's cursor is not hidden"
    );
    // A hidden cursor is answered with one pixel nobody can see.
    let hidden = desk
        .session
        .runtime
        .wayland
        .desktop_appearance
        .cursor
        .clone();

    game.forget_events(&mut desk.session);
    desk.open();
    let appearance = &desk.session.runtime.wayland.desktop_appearance;
    assert_eq!(
        appearance.cursor_presentation,
        CursorPresentation::Generation
    );
    assert_ne!(
        appearance.cursor, hidden,
        "the snipping tool drew no pointer over a game that hid its own"
    );
    desk.session.move_pointer_by(-120.0, -90.0);
    let from = crate::model::Point {
        x: held.x - 120.0,
        y: held.y - 90.0,
    };
    assert_eq!(
        pointer(&desk.session),
        from,
        "the pointer the game holds does not answer the hand in the snipping tool"
    );
    desk.session.button(true);
    desk.session.move_pointer_by(300.0, 200.0);
    desk.session.button(false);
    desk.session.save_taken_picture();
    assert!(
        desk.session
            .runtime
            .wayland
            .desktop_appearance
            .held_desktop_frame
            .is_none(),
        "the dragged rectangle did not close the snipping tool"
    );
    assert_eq!(
        desk.session.logged("clipboard_capture").len(),
        1,
        "the rectangle dragged out with the borrowed pointer was not copied"
    );
    desk.session.roundtrip(&mut game);
    assert_eq!(
        pointer_news(&game),
        Vec::new(),
        "the game was told about the pointer while the snipping tool had it"
    );
    assert_eq!(
        hand_travel(&game),
        (0.0, 0.0),
        "the game was told the hand's motion while the snipping tool had the pointer"
    );

    assert_eq!(
        pointer(&desk.session),
        held,
        "the pointer did not go back to where the game was holding it"
    );
    desk.session.move_pointer_by(30.0, 20.0);
    assert_eq!(
        pointer(&desk.session),
        held,
        "the game's hold on the pointer did not resume after the snip"
    );
    desk.session.roundtrip(&mut game);
    assert_eq!(
        hand_travel(&game),
        (30.0, 20.0),
        "the game was not told the hand's motion again after the snip"
    );
    assert_eq!(
        pointer_news(&game),
        Vec::new(),
        "giving the pointer back told the game something had happened to it"
    );
}

/// Locking while a picture's file has not been written yet ends that save:
/// the lock goes up in the same generation, and the saver asking afterwards
/// is told the picture was not saved.
#[test]
fn locking_before_the_saver_asks_refuses_the_picture_without_failing_the_desktop() {
    seeddesk_test_seal::seal_test!();
    let mut desk = SnippingDesk::start();
    let generation = desk.session.generation_process_id();
    desk.open();
    desk.session.tap(SCREEN);
    desk.session.tap(keys::ENTER);
    assert!(
        !desk.session.generation_state()["picture_save"].is_null(),
        "the picture waits for its saver"
    );
    let saver = desk
        .session
        .launches()
        .iter()
        .rev()
        .find_map(|launch| match launch {
            launches::HeadlessLaunch::Started(launch)
                if launch.application_id == launches::PICTURE_SAVER =>
            {
                Some(launch.clone())
            }
            _ => None,
        })
        .expect("taking a picture starts its saver");

    desk.session.chord(&[keys::LEFT_META], keys::L);
    assert!(desk.session.logged("desktop_event_failed").is_empty());
    assert!(desk.session.runtime.wayland.desktop_appearance.lock_screen);
    assert_eq!(desk.session.generation_process_id(), generation);
    assert!(desk.session.generation_state()["picture_save"].is_null());
    assert!(desk
        .session
        .runtime
        .wayland
        .desktop_appearance
        .held_desktop_frame
        .is_none());

    let file = tempfile::NamedTempFile::new().expect("the saver's private file");
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))
        .unwrap();
    let call = desk.session.call_desktop_service_as_with_descriptor(
        &saver,
        br#"{"service":"picture_save","version":1}"#,
        Some(OwnedFd::from(file.reopen().unwrap())),
    );
    let answer: serde_json::Value =
        serde_json::from_slice(&desk.session.answer(&call)).expect("the desktop answers the saver");
    assert_eq!(answer["saved"], false, "{answer}");
    assert_eq!(fs::read(file.path()).unwrap(), Vec::<u8>::new());
    assert_eq!(desk.session.generation_process_id(), generation);
    assert!(desk.session.logged("desktop_event_failed").is_empty());
}

/// A question triggered while the snipping tool holds a frozen still is deferred rather than
/// interrupting selection; controls keep running under the active theme and the question appears
/// immediately when released.
#[test]
fn a_question_asked_while_a_still_is_held_waits_for_the_snipping_tool() {
    use seeddesk_ui::appearance::{self as visual, Snapshot, Store};
    seeddesk_test_seal::seal_test!();
    let mut appearance = Snapshot::default();
    appearance.preferences.theme = visual::theme::ThemeName::new("paper").unwrap();
    let mut desk = SnippingDesk::start_with(|start| {
        start.home_file(
            ".config/seeddesk/appearance/preferences.json",
            serde_json::to_vec(&appearance).unwrap(),
        )
    });
    let generation = desk.session.generation_process_id();
    let held = desk.open();
    let (_tracker, question) = super::desktop_tools::ask_for_the_window_list(&mut desk.session, 2);
    assert!(desk.session.logged("desktop_event_failed").is_empty());
    let standing = &desk.session.runtime.wayland.desktop_appearance;
    assert_eq!(standing.held_desktop_frame, Some(held));
    assert_eq!(standing.scene_plane, ScenePlane::Inspection);

    // The tool still has the keyboard, and taking the whole display takes it.
    desk.session.tap(SCREEN);
    desk.session.tap(keys::ENTER);
    let standing = &desk.session.runtime.wayland.desktop_appearance;
    assert!(
        standing.held_desktop_frame.is_some(),
        "the picture keeps its still until it is saved"
    );
    assert_ne!(standing.scene_plane, ScenePlane::Exclusive);
    desk.session.save_taken_picture();
    let standing = &desk.session.runtime.wayland.desktop_appearance;
    assert_eq!(standing.held_desktop_frame, None);
    assert_eq!(
        standing.scene_plane,
        ScenePlane::Exclusive,
        "the question is shown once nothing is held"
    );

    // While it stands, Print opens no tool over it.
    desk.session.tap(PRINT);
    assert_eq!(
        desk.session
            .runtime
            .wayland
            .desktop_appearance
            .held_desktop_frame,
        None
    );
    assert_eq!(
        desk.session
            .runtime
            .wayland
            .desktop_tools
            .state()
            .requests
            .iter()
            .map(|request| request.id)
            .collect::<Vec<_>>(),
        [question]
    );
    assert_eq!(desk.session.generation_process_id(), generation);
    assert!(desk.session.logged("desktop_event_failed").is_empty());
    let store = Store::new(visual::directory_for_home(
        desk.session.directory().join("home"),
    ));
    assert_eq!(
        store.load().unwrap().preferences.theme.as_str(),
        "paper",
        "the person's theme is kept"
    );
}
