//! The clipboard history keeps earlier copies so they can be put back, and
//! never keeps what a password manager, a password field or a locked session
//! hands the clipboard. Real Wayland programs copy here; the generation's
//! policy is stated through the actions it sends.
use super::clipboard_data_control::{DataControl, Protocol};
use super::probe::*;
use super::*;
use crate::desktop_protocol::{
    ClipboardHistoryEntry, ClipboardHistoryForget, ClipboardHistoryKind, ClipboardHistoryPolicy,
};
use smithay_client_toolkit::reexports::protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    zwp_text_input_v3::{ContentHint, ContentPurpose},
};

fn act(session: &mut HeadlessSession, action: DesktopAction) {
    session.runtime.handle_desktop_action_with_resources(
        action,
        &mut PreparedPreferenceWrite::untagged(),
        &mut PreparedExecutableResponse::empty(),
    );
    session.settle();
}

fn keep(session: &mut HeadlessSession, keep: u32, never_remember: &[&str]) {
    act(
        session,
        DesktopAction::ConfigureClipboardHistory {
            policy: ClipboardHistoryPolicy {
                keep,
                never_remember: never_remember.iter().map(|id| (*id).to_owned()).collect(),
            },
        },
    );
}

fn history(session: &HeadlessSession) -> Vec<ClipboardHistoryEntry> {
    session.runtime.wayland.clipboard_history.entries()
}

fn previews(session: &HeadlessSession) -> Vec<String> {
    history(session)
        .into_iter()
        .map(|entry| entry.preview)
        .collect()
}

/// The kept copies on disk, by directory name.
fn on_disk(session: &HeadlessSession) -> Vec<String> {
    let directory = session
        .runtime
        .wayland
        .clipboard_history
        .directory()
        .expect("a history directory")
        .to_owned();
    let mut names = match fs::read_dir(directory) {
        Ok(listing) => listing
            .map(|item| item.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("list the history: {error}"),
    };
    names.sort();
    names
}

#[track_caller]
fn focus(session: &mut HeadlessSession, probe: &mut Probe, title: &str) -> u32 {
    session.focus_window(probe, title)
}

/// Copies `text` from `probe` and waits until the desktop has read it.
fn copy(session: &mut HeadlessSession, probe: &mut Probe, serial: u32, text: &str) {
    copy_types(session, probe, serial, &["text/plain;charset=utf-8"], text);
}

fn copy_types(
    session: &mut HeadlessSession,
    probe: &mut Probe,
    serial: u32,
    types: &[&str],
    text: &str,
) {
    probe.set_selection_types(session, serial, types, text.as_bytes());
    session.wait_for("the desktop to read the copy", |session| {
        session.roundtrip(probe);
        session.runtime.wayland.clipboard_backup_ready()
            || types.contains(&"x-kde-passwordManagerHint")
    });
}

fn wait_saved(session: &mut HeadlessSession, saved: usize) {
    session.wait_for("kept copies to be written", |session| {
        session.settle();
        history(session).iter().filter(|entry| entry.saved).count() == saved
    });
}

/// A copy stays in memory while it is on the clipboard and is written once a
/// newer copy replaces it; both are listed newest first, and the same copy
/// made again does not add a second entry.
#[test]
fn a_copy_is_kept_once_a_newer_copy_replaces_it_and_a_repeat_adds_nothing() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    keep(&mut session, 10, &[]);
    let mut notepad = session.connect_as(ProbeIdentity::new("notepad", 1));
    notepad.create_window(&mut session, "Notepad", (500, 400), None);
    let serial = focus(&mut session, &mut notepad, "Notepad");

    copy(&mut session, &mut notepad, serial, "first words");
    let first = history(&session);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].kind, ClipboardHistoryKind::Text);
    assert_eq!(first[0].preview, "first words");
    assert_eq!(first[0].source.application_id.as_deref(), Some("notepad"));
    assert!(
        !first[0].saved,
        "the copy on the clipboard is held in memory"
    );
    assert!(on_disk(&session).is_empty());

    copy(&mut session, &mut notepad, serial, "second words");
    wait_saved(&mut session, 1);
    assert_eq!(previews(&session), ["second words", "first words"]);
    assert_eq!(on_disk(&session).len(), 1);

    copy(&mut session, &mut notepad, serial, "second words");
    session.settle();
    assert_eq!(
        previews(&session),
        ["second words", "first words"],
        "copying the same thing again adds no entry"
    );
}

/// What password managers and password fields hand the clipboard, and what is
/// copied while the session is locked or from a program the person excluded,
/// is never kept — and none of them costs the copy before it.
#[test]
fn secrets_password_fields_locked_sessions_and_excluded_programs_are_never_kept() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    keep(&mut session, 10, &["Org.KeePassXC.KeePassXC", "vault"]);
    let mut notepad = session.connect_as(ProbeIdentity::new("notepad", 1));
    notepad.create_window(&mut session, "Notepad", (500, 400), None);
    let serial = focus(&mut session, &mut notepad, "Notepad");
    copy(&mut session, &mut notepad, serial, "ordinary words");

    // Marked secret: never even read.
    copy_types(
        &mut session,
        &mut notepad,
        serial,
        &["text/plain;charset=utf-8", "x-kde-passwordManagerHint"],
        "marked secret",
    );
    wait_saved(&mut session, 1);
    assert_eq!(previews(&session), ["ordinary words"]);

    let manager: ZwpTextInputManagerV3 = notepad.bind_global("zwp_text_input_manager_v3", 1);
    let field = manager.get_text_input(notepad.seat(), &notepad.handle(), ());
    field.enable();
    field.set_content_type(ContentHint::SensitiveData, ContentPurpose::Password);
    field.commit();
    session.roundtrip(&mut notepad);
    copy(&mut session, &mut notepad, serial, "typed password");
    assert_eq!(previews(&session), ["ordinary words"]);
    field.disable();
    field.commit();
    session.roundtrip(&mut notepad);

    // A program excluded by the identity its window declares, matched
    // without regard to case, and one excluded by its registry identity.
    let mut keepass = session.connect_as(ProbeIdentity::new("desktop-entry", 2));
    keepass.create_window_declaring(
        &mut session,
        "KeePassXC",
        "org.keepassxc.KeePassXC",
        (400, 300),
    );
    let keepass_serial = focus(&mut session, &mut keepass, "KeePassXC");
    copy(
        &mut session,
        &mut keepass,
        keepass_serial,
        "unmarked password",
    );
    let mut vault = session.connect_as(ProbeIdentity::new("vault", 3));
    vault.create_window(&mut session, "Vault", (400, 300), None);
    let vault_serial = focus(&mut session, &mut vault, "Vault");
    copy(&mut session, &mut vault, vault_serial, "vault password");
    assert_eq!(previews(&session), ["ordinary words"]);

    // A program with no window copying while the session is locked: a
    // saved command, which may use the clipboard without focus.
    session.chord(&[keys::LEFT_META], keys::L);
    assert!(session.runtime.wayland.desktop_appearance.lock_screen);
    let mut script = session.connect_as(ProbeIdentity {
        clipboard_without_focus: true,
        desktop_tools: false,
        ..ProbeIdentity::new("desktop-entry", 4)
    });
    let control = DataControl::bind(&mut session, &mut script, Protocol::Ext);
    control.copy(
        &mut session,
        &mut script,
        "text/plain;charset=utf-8",
        b"copied while locked",
    );
    session.wait_for("the desktop to read the locked copy", |session| {
        session.roundtrip(&mut script);
        session.runtime.wayland.clipboard_backup_ready()
    });
    assert_eq!(previews(&session), ["ordinary words"]);
    assert_eq!(on_disk(&session).len(), 1);
}

/// A program that takes its own copy back off the clipboard, or replaces it
/// with an empty copy — what password managers do when their time is up —
/// leaves nothing kept, in memory or on disk.
#[test]
fn a_copy_its_program_clears_or_empties_leaves_nothing_behind() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    keep(&mut session, 10, &[]);
    let mut manager = session.connect_as(ProbeIdentity::new("password-tool", 1));
    manager.create_window(&mut session, "Passwords", (500, 400), None);
    let serial = focus(&mut session, &mut manager, "Passwords");

    copy(&mut session, &mut manager, serial, "cleared secret");
    assert_eq!(previews(&session), ["cleared secret"]);
    manager.extra_data_device(3).set_selection(None, serial);
    session.roundtrip(&mut manager);
    session.settle();
    assert!(history(&session).is_empty(), "a cleared copy stays listed");

    copy(&mut session, &mut manager, serial, "emptied secret");
    copy(&mut session, &mut manager, serial, "");
    session.settle();
    assert!(history(&session).is_empty(), "an emptied copy stays listed");
    assert!(on_disk(&session).is_empty());
}

/// A kept copy put back is on the clipboard in the form it was kept in and at
/// the top of the history, even after the program that copied it is gone;
/// forgetting copies removes them from the history and the disk.
#[test]
fn a_kept_copy_is_put_back_and_forgotten() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    keep(&mut session, 10, &[]);
    let mut notepad = session.connect_as(ProbeIdentity::new("notepad", 1));
    notepad.create_window(&mut session, "Notepad", (500, 400), None);
    let serial = focus(&mut session, &mut notepad, "Notepad");
    copy(&mut session, &mut notepad, serial, "older words");
    copy(&mut session, &mut notepad, serial, "middle words");
    copy(&mut session, &mut notepad, serial, "newest words");
    wait_saved(&mut session, 2);
    let older = history(&session)[2].entry;
    notepad.disconnect(&mut session);

    act(
        &mut session,
        DesktopAction::RestoreClipboardHistory { entry: older },
    );
    assert_eq!(
        previews(&session),
        ["older words", "newest words", "middle words"]
    );
    let mut reader = session.connect();
    reader.create_window(&mut session, "Reader", (400, 300), None);
    focus(&mut session, &mut reader, "Reader");
    assert_eq!(
        reader.paste_as(&mut session, "text/plain;charset=utf-8", |_| {}),
        b"older words"
    );
    wait_saved(&mut session, 3);

    let middle = history(&session)
        .into_iter()
        .find(|entry| entry.preview == "middle words")
        .unwrap()
        .entry;
    act(
        &mut session,
        DesktopAction::ForgetClipboardHistory {
            forget: ClipboardHistoryForget::Entries {
                entries: vec![middle],
            },
        },
    );
    assert_eq!(previews(&session), ["older words", "newest words"]);
    session.wait_for("the forgotten copy to leave the disk", |session| {
        session.settle();
        on_disk(session).len() == 2
    });
    act(
        &mut session,
        DesktopAction::ForgetClipboardHistory {
            forget: ClipboardHistoryForget::All,
        },
    );
    assert!(history(&session).is_empty());
    session.wait_for("every kept copy to leave the disk", |session| {
        session.settle();
        on_disk(session).is_empty()
    });
}

/// The history keeps as many copies as the policy says, forgetting the
/// oldest; a desktop's own copy is kept only when it asks; and with the
/// history off nothing new is kept while kept copies stay.
#[test]
fn the_policy_bounds_the_history_and_decides_for_the_desktop_s_own_copies() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    keep(&mut session, 2, &[]);
    let mut notepad = session.connect_as(ProbeIdentity::new("notepad", 1));
    notepad.create_window(&mut session, "Notepad", (500, 400), None);
    let serial = focus(&mut session, &mut notepad, "Notepad");
    for words in ["one", "two", "three", "four"] {
        copy(&mut session, &mut notepad, serial, words);
    }
    // Bounded at once, however far the writer has got with the copies.
    assert_eq!(previews(&session), ["four", "three", "two"]);
    wait_saved(&mut session, 2);
    assert_eq!(previews(&session), ["four", "three", "two"]);
    session.wait_for("the oldest copy to leave the disk", |session| {
        session.settle();
        on_disk(session).len() == 2
    });

    let text = |text: &str| {
        vec![ClipboardContent {
            mime_types: vec!["text/plain;charset=utf-8".to_owned()],
            source: ClipboardSource::Text {
                text: text.to_owned(),
            },
        }]
    };
    act(
        &mut session,
        DesktopAction::SetClipboard {
            contents: text("shell label"),
            remember: true,
        },
    );
    assert_eq!(previews(&session)[0], "shell label");
    assert_eq!(history(&session)[0].source, Default::default());
    act(
        &mut session,
        DesktopAction::SetClipboard {
            contents: text("not for the history"),
            remember: false,
        },
    );
    assert_eq!(previews(&session)[0], "shell label");

    keep(&mut session, 0, &[]);
    copy(&mut session, &mut notepad, serial, "while off");
    session.settle();
    assert!(!previews(&session).contains(&"while off".to_owned()));
    assert!(
        !history(&session).is_empty(),
        "turning the history off forgets nothing"
    );
}
