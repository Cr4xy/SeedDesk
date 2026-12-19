//! A window of one launch shows content of another through
//! `seeddesk-hosted-content-v1`, as a SeedTerm window shows a tab another
//! SeedTerm started. While that window holds the keyboard, the content's
//! launch is the one the person is working in, and nothing else is: not the
//! window's own launch, not a launch whose content it showed before, and not
//! a launch that only says so itself.
use super::clipboard_data_control::{DataControl, Protocol};
use super::probe::*;
use super::x_probe::XProbe;
use super::*;
use seeddesk_protocol_clients::hosted_content::{
    seeddesk_hosted_content_manager_v1::SeeddeskHostedContentManagerV1,
    seeddesk_hosted_content_v1::{self, SeeddeskHostedContentV1},
};
use std::sync::{Arc, OnceLock};

::wayland_client::delegate_noop!(ProbeState: ignore SeeddeskHostedContentManagerV1);

probe_dispatch!(SeeddeskHostedContentV1, Arc<OnceLock<String>> => |_, _, event, told| {
    let seeddesk_hosted_content_v1::Event::Token { token } = event else {
        unreachable!("seeddesk-hosted-content-v1 declares no other event");
    };
    told.set(token).expect("a loan is told its token once");
});

pub(super) struct Loan {
    object: SeeddeskHostedContentV1,
    pub(super) token: Option<String>,
}

impl Loan {
    pub(super) fn lend(session: &mut HeadlessSession, probe: &mut Probe) -> Self {
        let manager: SeeddeskHostedContentManagerV1 =
            probe.bind_global("seeddesk_hosted_content_manager_v1", 1);
        let told = Arc::new(OnceLock::new());
        let object = manager.lend(&probe.handle(), Arc::clone(&told));
        session.roundtrip(probe);
        Self {
            object,
            token: told.get().cloned(),
        }
    }

    pub(super) fn token(&self) -> &str {
        self.token.as_deref().expect("the loan was given a token")
    }

    fn end(self, session: &mut HeadlessSession, probe: &mut Probe) {
        self.object.destroy();
        session.roundtrip(probe);
    }
}

/// `probe`'s window `window` shows the content `token` names, or its own.
pub(super) fn show(
    session: &mut HeadlessSession,
    probe: &mut Probe,
    window: usize,
    token: Option<&str>,
) {
    let manager: SeeddeskHostedContentManagerV1 =
        probe.bind_global("seeddesk_hosted_content_manager_v1", 1);
    manager.show(
        &probe.state.windows[window].surface,
        token.map(str::to_owned),
    );
    session.roundtrip(probe);
}

struct Copied {
    notepad: Probe,
    secret: &'static [u8],
}

impl Copied {
    fn start(session: &mut HeadlessSession) -> Self {
        let (notepad, _) =
            session.open_window_as(ProbeIdentity::new("notepad", 1), "Notepad", (500, 400));
        let mut copied = Self {
            notepad,
            secret: b"",
        };
        copied.copy(session, b"what the person copied");
        copied
    }

    fn copy(&mut self, session: &mut HeadlessSession, secret: &'static [u8]) {
        let press = session.focus_window(&mut self.notepad, "Notepad");
        self.notepad
            .set_selection(session, press, "text/plain", secret);
        session.wait_for_clipboard_backup(&mut self.notepad, "the desktop to retain the copy");
        self.secret = secret;
    }

    fn assert_reads(
        &mut self,
        session: &mut HeadlessSession,
        program: &mut Probe,
        reads: bool,
        when: &str,
    ) {
        session.roundtrip(program);
        let read = if reads {
            DataControl::paste(session, program, &mut self.notepad, "text/plain")
        } else {
            DataControl::read(session, program, &mut self.notepad, "text/plain").unwrap_or_default()
        };
        let expected: &[u8] = if reads { self.secret } else { b"" };
        assert_eq!(
            String::from_utf8_lossy(&read),
            String::from_utf8_lossy(expected),
            "{when}"
        );
    }
}

fn seedterm(launch: u64) -> ProbeIdentity {
    ProbeIdentity::new("seedterm", launch)
}

/// A program in a tab another SeedTerm gave away reads and replaces the
/// clipboard exactly while that tab is shown in the window holding the
/// keyboard, though the launch it belongs to has no window left.
#[test]
fn a_moved_tabs_program_uses_the_clipboard_while_its_tab_is_shown_and_focused() {
    seeddesk_test_seal::seal_test!();
    check_moved_tab(Protocol::Ext);
}

/// The same through the wlroots protocol, which `wl-copy` speaks.
#[test]
fn a_moved_tabs_wlroots_program_uses_the_clipboard_while_its_tab_is_shown_and_focused() {
    seeddesk_test_seal::seal_test!();
    check_moved_tab(Protocol::Wlr);
}

fn check_moved_tab(protocol: Protocol) {
    let mut session = HeadlessSession::start_default();
    let mut copied = Copied::start(&mut session);
    let mut giver = session.connect_as(seedterm(2));
    let mut program = session.connect_as(seedterm(2));
    let device = DataControl::bind(&mut session, &mut program, protocol);
    let (mut adopter, window) = session.open_window_as(seedterm(3), "SeedTerm", (500, 400));
    let mut own = session.connect_as(seedterm(3));
    let _own_device = DataControl::bind(&mut session, &mut own, protocol);
    session.raise_and_click(&mut adopter, "SeedTerm");

    // Without both sides' word the program is refused: what a person sees as
    // a copy that says it happened and pastes what was there before.
    copied.assert_reads(&mut session, &mut program, false, "no window shows the tab");
    device.copy(&mut session, &mut program, "text/plain", b"lost");
    assert_eq!(program.state.data_control.cancelled, 1);
    let loan = Loan::lend(&mut session, &mut giver);
    copied.assert_reads(
        &mut session,
        &mut program,
        false,
        "the giving launch's word alone let its program read the clipboard",
    );

    show(&mut session, &mut adopter, window, Some(loan.token()));
    copied.assert_reads(&mut session, &mut program, true, "the shown tab's program");
    copied.assert_reads(
        &mut session,
        &mut own,
        false,
        "a program in a tab that is not shown read the clipboard",
    );
    assert_eq!(session.runtime.front_launch(), Some(2));

    show(&mut session, &mut adopter, window, None);
    copied.assert_reads(&mut session, &mut program, false, "another tab is shown");
    device.copy(&mut session, &mut program, "text/plain", b"lost again");
    assert_eq!(program.state.data_control.cancelled, 2);
    copied.assert_reads(&mut session, &mut own, true, "the window's own tab");
    assert_eq!(session.runtime.front_launch(), Some(3));

    show(&mut session, &mut adopter, window, Some(loan.token()));
    let (mut elsewhere, _) =
        session.open_window_as(ProbeIdentity::new("calculator", 4), "Elsewhere", (400, 300));
    session.raise_and_click(&mut elsewhere, "Elsewhere");
    copied.assert_reads(&mut session, &mut program, false, "the window is unfocused");

    session.raise_and_click(&mut adopter, "SeedTerm");
    copied.assert_reads(&mut session, &mut program, true, "the tab has the keyboard");
    device.copy(&mut session, &mut program, "text/plain", b"from the tab");
    session.wait_for_clipboard_backup(&mut program, "the desktop to retain the tab's copy");
    assert_eq!(program.state.data_control.cancelled, 2);
    session.raise_and_click(&mut elsewhere, "Elsewhere");
    assert_eq!(
        elsewhere.read_selection(&mut session, &mut program),
        b"from the tab"
    );

    // Giver ends the loan (simulating shell exit) while the adopter window still names that token.
    copied.copy(&mut session, b"what the person copied next");
    session.raise_and_click(&mut adopter, "SeedTerm");
    copied.assert_reads(&mut session, &mut program, true, "the tab is still there");
    loan.end(&mut session, &mut giver);
    copied.assert_reads(&mut session, &mut program, false, "the tab is gone");
    copied.assert_reads(&mut session, &mut own, true, "the window's own tab");
    show(&mut session, &mut adopter, window, Some("never lent"));
    copied.assert_reads(&mut session, &mut program, false, "a token of nothing");
}

/// A tab moved on from window to window is its last window's: the one it
/// left loses it at once, and that SeedTerm ending changes nothing. The
/// SeedTerm that started the shell ending does.
#[test]
fn a_tab_moved_on_works_from_its_last_window_until_either_end_is_gone() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let mut copied = Copied::start(&mut session);
    let mut giver = session.connect_as(seedterm(2));
    let mut program = session.connect_as(seedterm(2));
    let _device = DataControl::bind(&mut session, &mut program, Protocol::Wlr);
    let loan = Loan::lend(&mut session, &mut giver);

    let (mut first, first_window) = session.open_window_as(seedterm(3), "First", (500, 400));
    let (mut second, second_window) = session.open_window_as(seedterm(4), "Second", (500, 400));
    show(&mut session, &mut first, first_window, Some(loan.token()));
    session.raise_and_click(&mut first, "First");
    copied.assert_reads(&mut session, &mut program, true, "its first window");

    show(&mut session, &mut second, second_window, Some(loan.token()));
    copied.assert_reads(&mut session, &mut program, false, "the window it left");
    session.raise_and_click(&mut second, "Second");
    copied.assert_reads(&mut session, &mut program, true, "its last window");
    first.disconnect(&mut session);
    session.raise_and_click(&mut second, "Second");
    copied.assert_reads(&mut session, &mut program, true, "the first one ended");

    second.close_window(&mut session, second_window);
    let third_window = second.create_window(&mut session, "Third", (500, 400), None);
    session.raise_and_click(&mut second, "Third");
    copied.assert_reads(&mut session, &mut program, false, "its window closed");

    show(&mut session, &mut second, third_window, Some(loan.token()));
    copied.assert_reads(&mut session, &mut program, true, "it is shown again");
    giver.disconnect(&mut session);
    copied.assert_reads(
        &mut session,
        &mut program,
        false,
        "the SeedTerm that started it ended",
    );
}

/// Security invariant: a launch cannot gain clipboard access by lending unshown content, showing an
/// ungranted token, or showing own content unfocused; non-launch connections can neither lend nor
/// show.
#[test]
fn one_launchs_word_alone_gains_nothing() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let mut copied = Copied::start(&mut session);
    let mut giver = session.connect_as(seedterm(2));
    let mut tab = session.connect_as(seedterm(2));
    let _tab_device = DataControl::bind(&mut session, &mut tab, Protocol::Ext);
    let loan = Loan::lend(&mut session, &mut giver);
    let (mut adopter, window) = session.open_window_as(seedterm(3), "SeedTerm", (500, 400));
    show(&mut session, &mut adopter, window, Some(loan.token()));

    let (mut unrelated, unrelated_window) =
        session.open_window_as(ProbeIdentity::new("unrelated", 5), "Unrelated", (400, 300));
    let _device = DataControl::bind(&mut session, &mut unrelated, Protocol::Ext);
    let own = Loan::lend(&mut session, &mut unrelated);
    let own_token = own.token().to_owned();
    show(
        &mut session,
        &mut unrelated,
        unrelated_window,
        Some(&own_token),
    );
    session.raise_and_click(&mut adopter, "SeedTerm");
    copied.assert_reads(
        &mut session,
        &mut unrelated,
        false,
        "a launch showing its own content without the keyboard",
    );
    copied.assert_reads(&mut session, &mut tab, true, "the tab that is shown");

    let guess = "0".repeat(loan.token().len());
    show(&mut session, &mut unrelated, unrelated_window, Some(&guess));
    copied.assert_reads(&mut session, &mut unrelated, false, "a guessed token");
    copied.assert_reads(&mut session, &mut tab, true, "the tab that is shown");

    let mut unlaunched = session.connect();
    assert!(
        Loan::lend(&mut session, &mut unlaunched).token.is_none(),
        "a connection of no launch lent content"
    );
    let unlaunched_window = unlaunched.create_window(&mut session, "No launch", (400, 300), None);
    show(
        &mut session,
        &mut unlaunched,
        unlaunched_window,
        Some(loan.token()),
    );
    session.raise_and_click(&mut unlaunched, "No launch");
    copied.assert_reads(
        &mut session,
        &mut tab,
        false,
        "a window of no launch showed the tab",
    );
}

#[test]
fn a_launch_lends_a_bounded_amount() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let mut giver = session.connect_as(seedterm(2));
    let mut loans: Vec<Loan> = (0..64)
        .map(|_| Loan::lend(&mut session, &mut giver))
        .collect();
    assert!(loans.iter().all(|loan| loan.token.is_some()));
    let over = Loan::lend(&mut session, &mut giver);
    assert!(over.token.is_none(), "a launch lent without end");
    let mut other = session.connect_as(seedterm(3));
    assert!(Loan::lend(&mut session, &mut other).token.is_some());
    loans.remove(0).end(&mut session, &mut giver);
    assert!(Loan::lend(&mut session, &mut giver).token.is_some());
}

/// A program the moved tab's shell asks the desktop to start opens in front,
/// as one started from a tab that never moved: the person's press on the
/// window showing the tab stands behind it.
#[test]
fn a_launch_asked_for_in_a_moved_tab_opens_in_front() {
    use crate::desktop_protocol::LaunchActivationTarget;
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let mut giver = session.connect_as(seedterm(2));
    let (mut adopter, window) = session.open_window_as(seedterm(3), "SeedTerm", (500, 400));
    let (_opened, _) = session.open_window_as(
        ProbeIdentity::new("calculator", 9),
        "Calculator",
        (300, 200),
    );
    let target = session.window_id("Calculator");
    let ask = |session: &mut HeadlessSession| {
        session.runtime.wayland.application_service_activation(
            "seedterm",
            DesktopApplicationInstance::Launch { serial: 2 },
            "calculator",
            LaunchActivationTarget::RegisteredApplication,
        )
    };
    session.raise_and_click(&mut adopter, "SeedTerm");
    assert!(ask(&mut session).is_none(), "its tab is not shown");
    let loan = Loan::lend(&mut session, &mut giver);
    show(&mut session, &mut adopter, window, Some(loan.token()));
    let prepared = ask(&mut session).expect("the press on the shown tab stands behind it");
    assert!(ask(&mut session).is_none(), "one press opens one program");
    let token = session
        .runtime
        .wayland
        .issue_prepared_activation_token(prepared);
    assert!(session
        .runtime
        .wayland
        .consume_activation_for_window(&token, target));

    show(&mut session, &mut adopter, window, None);
    session.raise_and_click(&mut adopter, "SeedTerm");
    assert!(ask(&mut session).is_none(), "another tab is shown");
}

/// X programs of the moved tab's launch read the clipboard under the same
/// rule: their server belongs to the launch that started the shell.
#[test]
fn a_moved_tabs_x_program_reads_the_clipboard_while_its_tab_is_shown_and_focused() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::single("Virtual-1", 1600, 1000)
            .x_servers()
            .application(super::launches::StandIn::seedterm()),
    );
    let (_giving, mut giver, display) = session.open_terminal_titled("Giving terminal");
    let (_adopting, mut adopter) = session.launch_terminal_titled("Adopting terminal");
    let mut copied = Copied::start(&mut session);
    let mut program = session.x_connect(display);
    let mut paste = |session: &mut HeadlessSession, program: &mut XProbe| {
        program.paste(session, "text/plain", |session| {
            session.roundtrip(&mut copied.notepad);
        })
    };
    session.raise_and_click(&mut giver, "Giving terminal");
    program.wait_for_offered_clipboard(&mut session);
    assert_eq!(
        paste(&mut session, &mut program).as_deref(),
        Some(b"what the person copied".as_slice()),
        "its own window has the keyboard"
    );

    let loan = Loan::lend(&mut session, &mut giver);
    session.raise_and_click(&mut adopter, "Adopting terminal");
    assert_eq!(paste(&mut session, &mut program), None, "not shown");
    show(&mut session, &mut adopter, 0, Some(loan.token()));
    assert_eq!(
        paste(&mut session, &mut program).as_deref(),
        Some(b"what the person copied".as_slice()),
        "the window with the keyboard shows its tab"
    );
    show(&mut session, &mut adopter, 0, None);
    assert_eq!(paste(&mut session, &mut program), None, "shown no more");
}
