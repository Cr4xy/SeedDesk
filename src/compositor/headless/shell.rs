//! The shell a session starts with, end to end on a headless session: where
//! its pointer begins, the Start menu the Super key and the Menu button open,
//! the Menu button's mark floating under a resting pointer, the arrow growing
//! when the pointer is shaken, and the reload key the broker keeps for itself.
//!
//! These are what the full VM layer's `shell-input` case asserted about the
//! broker and the generation together, and what `reload-vt` asserted about the
//! reload key reaching the desktop. Here they run on the real broker loop and
//! the real generation, with the one clock both share moved by the test, so a
//! float that has to keep moving and an arrow that has to come back down are
//! read on exact instants instead of on frames a starved guest happened to
//! scan out. What a frame shows — the bar, the arrow's pixels, the snipping
//! tool's captures — stays with the VM case, which draws.

use super::probe::middle;
use super::*;

const PRIMARY: (u16, u16) = (1280, 800);
const SECOND: (u16, u16) = (1024, 768);

fn start() -> HeadlessSession {
    HeadlessSession::start(&[
        VirtualDisplay::new("Virtual-1", PRIMARY.0, PRIMARY.1),
        VirtualDisplay::new("Virtual-2", SECOND.0, SECOND.1),
    ])
}

fn start_menu(session: &mut HeadlessSession) -> Option<String> {
    let inventory = session.inventory();
    let menus = inventory.all(|node| node.role == "menu" && node.label == "Start menu");
    assert!(
        menus.len() <= 1,
        "{} Start menus stand at once",
        menus.len()
    );
    let (_, menu) = menus.first()?;
    let output = menu.parent.expect("the Start menu stands on an output");
    inventory.desktop()[output].control_id.clone()
}

fn menu_button(session: &mut HeadlessSession, output: &str) -> crate::model::Point {
    let inventory = session.inventory();
    let display = inventory
        .desktop()
        .iter()
        .position(|node| node.role == "output" && node.control_id.as_deref() == Some(output))
        .unwrap_or_else(|| panic!("no display is {output}"));
    let (_, button) = inventory.one(&format!("the Menu button of {output}"), |node| {
        node.role == "button" && node.label == "Menu" && inventory.descends_from(node, display)
    });
    centre(button)
}

/// Composed shell scene excluding the pointer. `host.rs` withholds host inputs that could alter it,
/// so between manual clock ticks only the shell's own responses change it.
fn composed(session: &HeadlessSession) -> (Vec<SolidSceneElement>, Vec<RasterSceneElement>) {
    (
        session.runtime.wayland.desktop_scene.clone(),
        session.runtime.wayland.desktop_scene_rasters.clone(),
    )
}

/// How far the drawn pointer reaches below its hotspot, in the units its
/// spans are declared in: the arrow's own depth, which is what a person sees
/// grow.
fn arrow_depth(session: &HeadlessSession) -> i32 {
    let cursor = &session.runtime.wayland.desktop_appearance.cursor;
    assert!(!cursor.is_empty(), "the desktop draws no pointer at all");
    cursor
        .iter()
        .map(|span| span.dy + span.height)
        .max()
        .expect("a drawn pointer")
}

/// A session's pointer begins in the middle of its primary display: the
/// generation answers the broker's first restore with where a session starts,
/// and the broker puts its one pointer there before anything moved it.
#[test]
fn a_session_begins_with_its_pointer_in_the_middle_of_its_primary_display() {
    seeddesk_test_seal::seal_test!();
    let session = start();
    let primary = session.layout()[0];
    assert_eq!(
        (primary.width, primary.height),
        (i32::from(PRIMARY.0), i32::from(PRIMARY.1)),
        "the first display is not the primary one this scenario starts on"
    );
    assert_eq!(
        session.runtime.wayland.physical_pointer.position(),
        middle(primary),
        "a session began with its pointer somewhere other than the middle of its primary display"
    );
}

#[test]
fn the_menu_button_mark_floats_under_a_resting_pointer_and_settles_once_it_leaves() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let rested = composed(&session);

    // The Menu button owns the bottom-left corner, so a pointer pushed into
    // the corner is on it.
    session.move_pointer(point(1.0, f64::from(PRIMARY.1) - 2.0));
    // 1.5s breathing cycle quantized to 1/8 px, so it pauses briefly near each apex without staying
    // still for long across two cycles or returning to rest.
    let frame = Duration::from_millis(33);
    let mut previous = composed(&session);
    let mut still = Duration::ZERO;
    let mut longest_still = Duration::ZERO;
    let mut elapsed = Duration::ZERO;
    let mut frames = 0;
    let mut moved = 0;
    while elapsed < Duration::from_secs(3) {
        session.advance(frame);
        elapsed += frame;
        frames += 1;
        let now = composed(&session);
        if now == previous {
            still += frame;
            longest_still = longest_still.max(still);
        } else {
            moved += 1;
            still = Duration::ZERO;
        }
        assert_ne!(
            now, rested,
            "the Menu button's mark was back on the bar {elapsed:?} into resting on it"
        );
        previous = now;
    }
    // Redrawn on the desktop's own frame-sized wake-ups: on most frames, and
    // never held longer than the quarter-second the top of a breath takes.
    // A float moved only by other wake-ups stands still for most of them.
    assert!(
        longest_still < Duration::from_millis(250),
        "the Menu button's mark stood still for {longest_still:?} while the pointer rested on it"
    );
    assert!(
        moved * 2 >= frames,
        "the Menu button's mark moved on only {moved} of {frames} frames while the pointer rested on it"
    );

    session.move_pointer(middle(session.layout()[0]));
    session.advance_in_steps(Duration::from_millis(400), Duration::from_millis(33));
    let settled = composed(&session);
    assert_eq!(
        settled, rested,
        "the Menu button's mark did not settle back exactly where it rested"
    );
    // And it costs nothing any more: a desktop that kept asking to be woken
    // would keep redrawing the mark forever.
    session.advance_in_steps(Duration::from_millis(1500), Duration::from_millis(33));
    assert_eq!(
        composed(&session),
        settled,
        "the Menu button's mark kept moving after the pointer left it"
    );
    assert_eq!(
        super::host::warnings_on_the_bar(&mut session),
        Vec::<String>::new()
    );
}

#[test]
fn super_and_the_menu_button_open_the_start_menu_on_their_own_display() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    assert_eq!(
        start_menu(&mut session),
        None,
        "a menu stood before anything opened one"
    );

    session.tap(keys::LEFT_META);
    assert_eq!(
        start_menu(&mut session).as_deref(),
        Some("output:Virtual-1"),
        "tapping Super opened no menu on the display the pointer is on"
    );
    session.tap(keys::LEFT_META);
    assert_eq!(
        start_menu(&mut session),
        None,
        "tapping Super again left the menu standing"
    );

    for output in ["output:Virtual-2", "output:Virtual-1"] {
        let button = menu_button(&mut session, output);
        session.click(button);
        assert_eq!(
            start_menu(&mut session).as_deref(),
            Some(output),
            "clicking the Menu button of {output} did not open the menu there"
        );
        if output == "output:Virtual-2" {
            session.click(button);
            assert_eq!(start_menu(&mut session), None);
        }
    }

    let second = session.layout()[1];
    session.move_pointer(middle(second));
    assert_eq!(
        start_menu(&mut session).as_deref(),
        Some("output:Virtual-1"),
        "the open menu left its own display while the pointer moved on another"
    );
    session.click(middle(second));
    assert_eq!(
        start_menu(&mut session),
        None,
        "clicking outside the open menu did not close it"
    );
}

/// The generation measures recent pointer travel against its clock; once still, only
/// desktop-requested wake-ups shrink the arrow (~1/6s to start descending, then back to rest) with
/// no further input events.
#[test]
fn shaking_the_pointer_grows_the_arrow_and_its_own_wakes_carry_it_home() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let centre = middle(session.layout()[0]);
    session.move_pointer(centre);
    session.advance_in_steps(Duration::from_secs(2), Duration::from_millis(100));
    let resting = arrow_depth(&session);

    for stroke in 0..16 {
        session.advance(Duration::from_millis(8));
        let offset = if stroke % 2 == 0 { 120.0 } else { -120.0 };
        session.move_pointer(point(centre.x + offset, centre.y));
    }
    let shaken = arrow_depth(&session);
    assert!(
        shaken > resting,
        "the shaken arrow reaches {shaken} below its hotspot, no deeper than the {resting} it rests at"
    );

    session.advance_in_steps(Duration::from_millis(150), Duration::from_millis(15));
    let settling = arrow_depth(&session);
    assert!(
        resting <= settling && settling < shaken,
        "a sixth of a second after the shake the arrow reaches {settling}, against \
         {shaken} when it ended and {resting} at rest: it is not being carried down"
    );

    session.advance_in_steps(Duration::from_secs(3), Duration::from_millis(15));
    assert_eq!(
        arrow_depth(&session),
        resting,
        "the arrow did not come all the way back to its resting size"
    );
}

/// Super+W is the broker's own key, and the broker tells the desktop about it
/// all the same, so the Super it was pressed with is never read as a bare tap
/// that puts the Start menu up.
#[test]
fn the_reload_key_is_the_brokers_and_puts_no_menu_up() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let generation = session.runtime.wayland.desktop.pid();
    session.chord(&[keys::LEFT_META], keys::W);
    session.advance(Duration::from_millis(500));
    assert_eq!(
        start_menu(&mut session),
        None,
        "the reload key left the Start menu standing"
    );
    assert!(session.runtime.wayland.desktop_error.is_none());
    assert_eq!(
        session.runtime.wayland.desktop.pid(),
        generation,
        "a reload with nothing staged replaced the running desktop"
    );
}
