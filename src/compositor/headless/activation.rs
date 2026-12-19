//! Which activation tokens move the keyboard, end to end on a headless
//! session.
//!
//! A program may hand the keyboard to another program's window only with an
//! XDG activation token the desktop issued it for a press the person just
//! made in it. The token is a capability: it is for the program it names, it
//! lasts five seconds, and it is spent the first time it is used, so a
//! window arriving in the background can never take the keyboard with a
//! token it made up, one meant for another program, one it kept too long, or
//! one already used.
//!
//! This is the broker's half of what the desktop VM layer's `reload` case
//! proved with `seeddesk-wayland-probe --activation-source` programs launched
//! from installed desktop entries, where a token's age was waited out in
//! real time. Here the programs are probes, and the five seconds are crossed
//! exactly on the session's clock.
//!
//! The press a token is asked for with is evidence of its own. A control acts
//! when the button or key that pressed it comes back up, and that is when a
//! program asks for its token. So a press is fresh for
//! `USER_INTENT_EVIDENCE_TTL_MILLIS` from the end of its gesture: from the
//! release of the same button or key on the same surface, or from the press
//! where no such release came. The tests below hold that window on the
//! manual clock, to the millisecond, together with the press's other
//! bindings: its serial, its surface, and one token per press.

use super::probe::*;
use super::*;
use crate::compositor::wayland_extensions::USER_INTENT_EVIDENCE_TTL_MILLIS;

fn start() -> HeadlessSession {
    HeadlessSession::start_default()
}

/// Whether `probe` holds the keyboard on `window`: the last keyboard enter or
/// leave it was sent was an enter there.
fn holds_keyboard(probe: &Probe, window: usize) -> bool {
    probe.has_keyboard(window)
}

/// Types a key to prove all prior desktop actions (including refused activations) were delivered:
/// the key must reach `keeps` and never `other`.
fn typed_reaches(
    session: &mut HeadlessSession,
    keeps: &mut Probe,
    other: &mut Probe,
) -> (bool, bool) {
    keeps.forget_events(session);
    other.forget_events(session);
    session.tap(45);
    session.roundtrip(keeps);
    session.roundtrip(other);
    let heard = |probe: &Probe| probe.keys().contains(&(45, true));
    (heard(keeps), heard(other))
}

/// Guards activation-token validation: forged, wrong-app, 5s-old, and already-spent tokens are
/// refused; a fresh token for the target succeeds 1ms before expiry.
#[test]
fn only_a_fresh_unspent_token_for_the_program_gives_it_the_keyboard() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut source = session.connect_as(ProbeIdentity::new("seedterm", 1));
    let source_window = source.create_window(&mut session, "Activation source", (500, 400), None);
    let source_id = session.window_id("Activation source");
    let press = |session: &mut HeadlessSession, source: &mut Probe| {
        session.raise("Activation source");
        session.click_window(source_id);
        session.roundtrip(source);
        source.last_press().expect("the press reached the source")
    };
    press(&mut session, &mut source);
    assert!(holds_keyboard(&source, source_window));

    let mut background = session.connect_as(ProbeIdentity::new("calculator", 2));
    let background_window =
        background.create_window(&mut session, "Activation background", (300, 200), None);
    let background_id = session.window_id("Activation background");
    let background_app_id = "org.seeddesk.Activationbackground";
    session.roundtrip(&mut source);
    assert!(!holds_keyboard(&background, background_window));
    assert!(
        session.generation_state()["attention_windows"]
            .as_array()
            .is_some_and(|windows| windows.iter().any(|window| *window == background_id)),
        "a window denied the keyboard is not marked for attention: {}",
        session.generation_state()["attention_windows"]
    );
    assert_eq!(
        typed_reaches(&mut session, &mut source, &mut background),
        (true, false)
    );

    background.activate(&mut session, background_window, "forged-activation-proof");
    assert_eq!(
        typed_reaches(&mut session, &mut source, &mut background),
        (true, false),
        "a made-up token gave the background window the keyboard"
    );

    let serial = press(&mut session, &mut source);
    let decoy = source.activation_token_for(
        &mut session,
        source_window,
        serial,
        "org.seeddesk.ActivationDecoy",
    );
    background.activate(&mut session, background_window, &decoy);
    assert_eq!(
        typed_reaches(&mut session, &mut source, &mut background),
        (true, false),
        "a token for another program gave the background window the keyboard"
    );

    let serial = press(&mut session, &mut source);
    let stale = source.activation_token_for(&mut session, source_window, serial, background_app_id);
    session.advance(Duration::from_secs(5));
    background.activate(&mut session, background_window, &stale);
    assert_eq!(
        typed_reaches(&mut session, &mut source, &mut background),
        (true, false),
        "a token five seconds old gave the background window the keyboard"
    );

    let serial = press(&mut session, &mut source);
    let valid = source.activation_token_for(&mut session, source_window, serial, background_app_id);
    session.advance(Duration::from_secs(5) - Duration::from_millis(1));
    background.activate(&mut session, background_window, &valid);
    session.roundtrip(&mut source);
    assert!(
        holds_keyboard(&background, background_window),
        "a fresh token for the background window's program did not give it the keyboard"
    );
    assert_eq!(
        typed_reaches(&mut session, &mut background, &mut source),
        (true, false)
    );

    press(&mut session, &mut source);
    assert!(holds_keyboard(&source, source_window));
    background.activate(&mut session, background_window, &valid);
    assert_eq!(
        typed_reaches(&mut session, &mut source, &mut background),
        (true, false),
        "a token already spent gave the background window the keyboard again"
    );
}

fn evidence() -> Duration {
    Duration::from_millis(USER_INTENT_EVIDENCE_TTL_MILLIS)
}

const SOURCE: &str = "Activation source";
const TARGET: &str = "Activation target";
const SECOND: &str = "Activation source second";
const TARGET_APP_ID: &str = "org.seeddesk.Activationtarget";

/// The person's program in front of a larger window of the program it hands
/// the keyboard to, which it therefore never covers completely.
struct Handoff {
    session: HeadlessSession,
    source: Probe,
    source_window: usize,
    target: Probe,
    target_window: usize,
}

impl Handoff {
    fn start() -> Self {
        let mut session = HeadlessSession::start_single("Virtual-1", 1600, 1000);
        let mut source = session.connect_as(ProbeIdentity::new("seedterm", 1));
        let source_window = source.create_window(&mut session, SOURCE, (600, 450), None);
        let mut target = session.connect_as(ProbeIdentity::new("calculator", 2));
        let target_window = target.create_window(&mut session, TARGET, (900, 700), None);
        session.raise(SOURCE);
        session.roundtrip(&mut source);
        Self {
            session,
            source,
            source_window,
            target,
            target_window,
        }
    }

    fn rectangle(&self, title: &str) -> Rect {
        self.session.client_rectangle(self.session.window_id(title))
    }

    fn on_source(&self) -> crate::model::Point {
        assert!(
            self.session.in_front(self.session.window_id(SOURCE)),
            "the source is not in front"
        );
        middle(self.rectangle(SOURCE))
    }

    /// A point on the target that the source in front of it does not cover.
    fn on_target(&self) -> crate::model::Point {
        let (target, source) = (self.rectangle(TARGET), self.rectangle(SOURCE));
        let inset = 24.0;
        let (left, top) = (f64::from(target.x) + inset, f64::from(target.y) + inset);
        let right = f64::from(target.x) + f64::from(target.width) - inset;
        let bottom = f64::from(target.y) + f64::from(target.height) - inset;
        [(left, top), (right, top), (left, bottom), (right, bottom)]
            .into_iter()
            .map(|(x, y)| crate::model::Point { x, y })
            .find(|point| !contains(source, *point))
            .expect("the source covers every corner of the larger target")
    }

    /// Brings the source in front and presses the primary button on it,
    /// leaving it down; answers with the serial the source was sent that
    /// press with.
    fn press_on_source(&mut self) -> u32 {
        self.session.raise(SOURCE);
        let point = self.on_source();
        self.session.move_pointer(point);
        self.session.button(true);
        self.session.roundtrip(&mut self.source);
        self.source
            .last_press()
            .expect("the press reached the source")
    }

    fn release(&mut self) {
        self.session.button(false);
        self.session.roundtrip(&mut self.source);
    }

    /// Requests an activation token for TARGET_APP_ID using `serial` from `window`; `window` holds
    /// keyboard focus so token validity depends solely on the press.
    fn token(&mut self, window: usize, title: &str, serial: u32) -> String {
        assert_eq!(
            self.session.runtime.wayland.focused_window,
            Some(self.session.window_id(title)),
            "{title} asked for a token without the keyboard"
        );
        self.source
            .activation_token_for(&mut self.session, window, serial, TARGET_APP_ID)
    }

    fn hands_on(&mut self, token: &str) -> bool {
        self.target
            .activate(&mut self.session, self.target_window, token);
        match typed_reaches(&mut self.session, &mut self.target, &mut self.source) {
            (true, false) => true,
            (false, true) => false,
            heard => panic!("the typed key reached (target, source) = {heard:?}"),
        }
    }
}

fn contains(rectangle: Rect, point: crate::model::Point) -> bool {
    point.x >= f64::from(rectangle.x)
        && point.y >= f64::from(rectangle.y)
        && point.x < f64::from(rectangle.x) + f64::from(rectangle.width)
        && point.y < f64::from(rectangle.y) + f64::from(rectangle.height)
}

fn last_key_press(probe: &Probe) -> u32 {
    probe
        .state
        .events
        .iter()
        .rev()
        .find_map(|event| match event {
            ProbeEvent::Key {
                pressed: true,
                serial,
                ..
            } => Some(*serial),
            _ => None,
        })
        .expect("a key reached the probe")
}

/// Guards that a held-then-released click resets activation-evidence expiry from release (to the
/// ms), yields only one token, and does not cover another window of the same app.
#[test]
fn a_press_hands_the_keyboard_on_from_the_release_that_ends_it() {
    seeddesk_test_seal::seal_test!();
    let mut desk = Handoff::start();
    let source_window = desk.source_window;

    let held = desk.press_on_source();
    desk.session.advance(evidence() * 2);
    desk.release();
    desk.session.advance(evidence());
    let token = desk.token(source_window, SOURCE, held);
    let second = desk.token(source_window, SOURCE, held);
    assert!(
        !desk.hands_on(&second),
        "one press bought a second token that moved the keyboard"
    );
    assert!(
        desk.hands_on(&token),
        "a press held longer than the evidence lasts did not count from its release"
    );

    let late = desk.press_on_source();
    desk.release();
    desk.session.advance(evidence() + Duration::from_millis(1));
    let stale = desk.token(source_window, SOURCE, late);
    assert!(!desk.hands_on(&stale), "a stale click moved the keyboard");

    // The release refreshes the press it ends and nothing else: another
    // window of the same program, now holding the keyboard, was never
    // pressed by it.
    let press = desk.press_on_source();
    desk.release();
    let other = desk
        .source
        .create_window(&mut desk.session, SECOND, (200, 150), None);
    desk.session.raise(SECOND);
    let other_id = desk.session.window_id(SECOND);
    desk.session.click_window(other_id);
    desk.session.roundtrip(&mut desk.source);
    let own = desk
        .source
        .last_press()
        .expect("the click reached the second window");
    let borrowed = desk.token(other, SECOND, press);
    assert!(
        !desk.hands_on(&borrowed),
        "a press on one window bought a token for another"
    );
    let token = desk.token(other, SECOND, own);
    assert!(
        desk.hands_on(&token),
        "the second window's own click bought nothing"
    );
}

/// A gesture that does not end where it began — carried off before its
/// release, still held while another button clicks, or never released — is
/// evidence from its press alone.
#[test]
fn a_gesture_that_ends_anywhere_else_hands_on_only_from_its_press() {
    seeddesk_test_seal::seal_test!();
    let mut desk = Handoff::start();
    let window = desk.source_window;

    // Carried off the source and let go over the target: the release is
    // still sent to the source, which the press grabbed, but it was not
    // made on it.
    let carried = desk.press_on_source();
    let away = desk.on_target();
    desk.session.move_pointer(away);
    desk.session.advance(evidence() * 2);
    desk.release();
    let token = desk.token(window, SOURCE, carried);
    assert!(
        !desk.hands_on(&token),
        "a press let go elsewhere counted from its release"
    );

    let stayed = desk.press_on_source();
    let back = desk.on_source();
    let away = desk.on_target();
    desk.session.move_pointer(away);
    desk.session.move_pointer(back);
    desk.session.advance(evidence() * 2);
    desk.release();
    let token = desk.token(window, SOURCE, stayed);
    assert!(
        desk.hands_on(&token),
        "a press carried away and back did not count from its release"
    );

    // Releasing another button on the same surface does not end or refresh the held primary press;
    // only the primary release refreshes evidence from that instant.
    let primary = desk.press_on_source();
    desk.session.advance(evidence() * 2);
    let point = desk.on_source();
    desk.session.secondary_click(point);
    desk.session.roundtrip(&mut desk.source);
    let token = desk.token(window, SOURCE, primary);
    assert!(
        !desk.hands_on(&token),
        "another button's release refreshed a held press"
    );
    desk.release();
    let token = desk.token(window, SOURCE, primary);
    assert!(
        desk.hands_on(&token),
        "the held button's own release did not refresh its press"
    );

    let still_down = desk.press_on_source();
    desk.session.advance(evidence() + Duration::from_millis(1));
    let token = desk.token(window, SOURCE, still_down);
    assert!(
        !desk.hands_on(&token),
        "a press still held past the window moved the keyboard"
    );
    desk.release();
}

/// A key is evidence from its release on the window it was pressed on, and a
/// key let go after the keyboard moved elsewhere is evidence from its press.
#[test]
fn a_key_hands_the_keyboard_on_from_its_release_on_the_window_it_was_pressed_on() {
    seeddesk_test_seal::seal_test!();
    let mut desk = Handoff::start();
    let window = desk.source_window;
    desk.press_on_source();
    desk.release();

    desk.session.key(keys::ENTER, true);
    desk.session.roundtrip(&mut desk.source);
    let held = last_key_press(&desk.source);
    desk.session.advance(evidence() * 2);
    desk.session.key(keys::ENTER, false);
    desk.session.advance(evidence());
    desk.session.roundtrip(&mut desk.source);
    let token = desk.token(window, SOURCE, held);
    assert!(
        desk.hands_on(&token),
        "a key held longer than the window did not count from its release"
    );

    desk.press_on_source();
    desk.release();
    desk.session.key(keys::ENTER, true);
    desk.session.roundtrip(&mut desk.source);
    let moved = last_key_press(&desk.source);
    desk.session.advance(evidence() * 2);
    let away = desk.on_target();
    desk.session.click(away);
    desk.session.roundtrip(&mut desk.target);
    desk.session.key(keys::ENTER, false);
    desk.session.roundtrip(&mut desk.target);
    desk.press_on_source();
    desk.release();
    let token = desk.token(window, SOURCE, moved);
    assert!(
        !desk.hands_on(&token),
        "a key let go on another window counted from its release"
    );
}
