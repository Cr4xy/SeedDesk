use super::authenticators::{self, Seen};
use super::file::{self, Refusal, Registered};
use super::register::{self, Answer};
use crate::pages::security_keys_form::{Job, Places, SecurityKeys};
use crate::service_locale::text;

use seeddesk_app_storage::test_support::Directory;
use seeddesk_control_ui::{Action, Model, View};

use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

const FIRST: &str = "S2V5T25l,cHVibGljMQ==,es256,+presence";
const SECOND: &str = "S2V5VHdv,cHVibGljMg==,es256,+presence";

fn key_file(directory: &Directory) -> PathBuf {
    directory.join("config/Yubico/u2f_keys")
}

fn count(path: &Path) -> Result<usize, Refusal> {
    file::keys(path, "alice").map(|keys| keys.len())
}

fn contents(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn only_the_accounts_first_line_counts_its_keys() {
    let document = format!("bob:{SECOND}\nalice:{FIRST}:{SECOND}\nalice:{FIRST}\n");
    assert_eq!(file::credentials(&document, "alice"), [FIRST, SECOND]);
    assert_eq!(file::credentials(&document, "bob"), [SECOND]);
    assert!(file::credentials(&document, "carol").is_empty());
    // A name is a whole first field, never the start of another's.
    assert!(file::credentials(&document, "ali").is_empty());
    assert!(file::credentials("alice:\n", "alice").is_empty());
    assert!(file::credentials("", "alice").is_empty());
}

#[test]
fn a_first_key_starts_the_accounts_line_after_every_other() {
    assert_eq!(
        file::with_credential("", "alice", FIRST).unwrap(),
        format!("alice:{FIRST}\n")
    );
    // Another account's line, missing its line break, keeps its keys.
    assert_eq!(
        file::with_credential(&format!("bob:{SECOND}"), "alice", FIRST).unwrap(),
        format!("bob:{SECOND}\nalice:{FIRST}\n")
    );
}

#[test]
fn another_key_joins_the_accounts_line_and_other_lines_stay_as_they_were() {
    let document = format!("bob:{FIRST}\nalice:{FIRST}\n\ncarol:{SECOND}\n");
    assert_eq!(
        file::with_credential(&document, "alice", SECOND).unwrap(),
        format!("bob:{FIRST}\nalice:{FIRST}:{SECOND}\n\ncarol:{SECOND}\n")
    );
    // A line ending in its separator gains no empty key.
    assert_eq!(
        file::with_credential("alice:\n", "alice", SECOND).unwrap(),
        format!("alice:{SECOND}\n")
    );
}

#[test]
fn a_key_handle_already_registered_is_not_added_again() {
    let document = format!("bob:{SECOND}\nalice:{FIRST}\n");
    // The same key handle, whatever follows it.
    let again = FIRST.replace("+presence", "+presence+pin");
    assert_eq!(file::with_credential(&document, "alice", &again), None);
    // Another account's key is no reason to refuse it.
    assert!(file::with_credential(&document, "alice", SECOND).is_some());

    let directory = Directory::new("settings-security-keys-duplicate");
    let path = key_file(&directory);
    assert_eq!(file::register(&path, "alice", FIRST), Ok(Registered::Added));
    assert_eq!(
        file::register(&path, "alice", &again),
        Ok(Registered::AlreadyRegistered)
    );
    assert_eq!(contents(&path), format!("alice:{FIRST}\n"));
}

#[test]
fn removing_takes_out_only_the_accounts_lines_and_keeps_an_empty_file() {
    let document = format!("bob:{SECOND}\nalice:{FIRST}\ncarol:{FIRST}\nalice:{SECOND}\n");
    assert_eq!(
        file::without_account(&document, "alice"),
        format!("bob:{SECOND}\ncarol:{FIRST}\n")
    );

    let directory = Directory::new("settings-security-keys-remove");
    let path = key_file(&directory);
    assert_eq!(
        file::remove(&path, "alice"),
        Ok(()),
        "no file is nothing to do"
    );
    assert!(!path.exists());
    file::write(&path, &format!("alice:{FIRST}:{SECOND}\n")).unwrap();
    assert_eq!(count(&path), Ok(2));
    file::remove(&path, "alice").unwrap();
    assert_eq!(contents(&path), "");
    assert_eq!(count(&path), Ok(0));
}

#[test]
fn a_written_key_file_and_its_new_folders_belong_to_the_account_alone() {
    let directory = Directory::new("settings-security-keys-private");
    let path = key_file(&directory);
    assert_eq!(count(&path), Ok(0), "no file holds no keys");
    file::register(&path, "alice", FIRST).unwrap();
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(path.parent().unwrap()), 0o700);
    assert_eq!(mode(&directory.join("config")), 0o700);
}

#[test]
fn a_linked_key_file_is_refused_and_left_as_it_is() {
    let directory = Directory::new("settings-security-keys-link");
    let elsewhere = directory.join("elsewhere");
    directory.write("elsewhere", format!("alice:{FIRST}\n"));
    let path = key_file(&directory);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &path).unwrap();

    assert_eq!(file::read(&path), Err(Refusal::Link));
    assert_eq!(count(&path), Err(Refusal::Link));
    assert_eq!(file::register(&path, "alice", SECOND), Err(Refusal::Link));
    assert_eq!(file::remove(&path, "alice"), Err(Refusal::Link));
    assert_eq!(file::write(&path, ""), Err(Refusal::Link));
    assert!(std::fs::symlink_metadata(&path)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(contents(&elsewhere), format!("alice:{FIRST}\n"));
}

#[test]
fn a_folder_or_an_oversized_file_at_the_name_is_refused() {
    let directory = Directory::new("settings-security-keys-shape");
    let path = key_file(&directory);
    std::fs::create_dir_all(&path).unwrap();
    assert_eq!(file::read(&path), Err(Refusal::NotRegular));
    assert_eq!(
        file::register(&path, "alice", FIRST),
        Err(Refusal::NotRegular)
    );

    let large = directory.join("large/u2f_keys");
    directory.write("large/u2f_keys", vec![b'a'; file::MAXIMUM as usize + 1]);
    assert_eq!(file::read(&large), Err(Refusal::NotKeys));
    assert_eq!(
        file::register(&large, "alice", FIRST),
        Err(Refusal::NotKeys)
    );
    assert_eq!(
        std::fs::metadata(&large).unwrap().len(),
        file::MAXIMUM + 1,
        "the refused file is left as it is"
    );
}

#[test]
fn an_account_name_that_would_break_its_line_is_refused() {
    assert!(file::valid_user("alice"));
    assert!(file::valid_user("first.last@example"));
    for user in ["", "al:ice", "al ice", "alice\n", "al\tice"] {
        assert!(!file::valid_user(user), "{user:?}");
    }
}

#[test]
fn pamu2fcfg_output_is_one_credential_line_after_a_colon() {
    assert_eq!(
        register::credential(format!(":{FIRST}\n").as_bytes()),
        Some(FIRST.to_owned())
    );
    assert_eq!(
        register::credential(format!(":{FIRST}").as_bytes()),
        Some(FIRST.to_owned())
    );
    for refused in [
        String::new(),
        "\n".to_owned(),
        // A user name means `-n` was not honoured.
        format!("alice:{FIRST}\n"),
        FIRST.to_owned(),
        format!(":{FIRST}\n:{SECOND}\n"),
        format!(":{FIRST}:{SECOND}\n"),
        format!(":{FIRST} \n"),
        ":S2V5T25l\n".to_owned(),
        ":,cHVibGljMQ==\n".to_owned(),
        ":S2V5T25l,\n".to_owned(),
        format!(":{FIRST}\n\n"),
    ] {
        assert_eq!(
            register::credential(refused.as_bytes()),
            None,
            "{refused:?}"
        );
    }
    assert_eq!(register::credential(b":\xff,\xfe\n"), None);
}

/// A CTAPHID report descriptor: usage page 0xF1D0, usage 1, one input and
/// one output report of 64 bytes.
const FIDO: &[u8] = &[
    0x06, 0xD0, 0xF1, 0x09, 0x01, 0xA1, 0x01, 0x09, 0x20, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08,
    0x95, 0x40, 0x81, 0x02, 0x09, 0x21, 0x15, 0x00, 0x26, 0xFF, 0x00, 0x75, 0x08, 0x95, 0x40, 0x91,
    0x02, 0xC0,
];

const KEYBOARD: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xA1, 0x01, 0x05, 0x07, 0x19, 0xE0, 0x29, 0xE7, 0x15, 0x00, 0x25, 0x01,
    0x75, 0x01, 0x95, 0x08, 0x81, 0x02, 0x05, 0x08, 0x19, 0x01, 0x29, 0x05, 0x91, 0x02, 0xC0,
];

/// Registration as `ask` runs it, but counting the keys in `class` and
/// without a deadline, so the program's own end decides every outcome.
fn ask(program: &Path, class: &Path) -> Answer {
    register::ask_among(program, class, &AtomicBool::new(false), None)
}

fn hidraw(directory: &Directory, class: &str, name: &str, descriptor: &[u8]) {
    directory.write(
        format!("{class}/{name}/device/report_descriptor"),
        descriptor,
    );
}

/// Write an executable `#!/bin/sh` script with `body` at `path`. A child
/// writes it, so no descriptor this process holds open for writing can make
/// running it fail with "Text file busy" while another test forks.
fn write_fake(path: &Path, body: &str) {
    let mut writer = Command::new("/bin/sh")
        .args([
            "-c",
            "cat > \"$1.new\" && chmod 0700 \"$1.new\" && mv -- \"$1.new\" \"$1\"",
            "write-fake",
        ])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    writer
        .stdin
        .take()
        .unwrap()
        .write_all(format!("#!/bin/sh\n{body}\n").as_bytes())
        .unwrap();
    assert!(writer.wait().unwrap().success());
}

#[test]
fn a_missing_pamu2fcfg_is_reported_as_missing() {
    let directory = Directory::new("settings-security-keys-program");
    assert_eq!(
        ask(&directory.join("pamu2fcfg"), &directory.join("no-class")),
        Answer::Missing
    );
}

#[test]
fn fido_report_descriptors_are_told_from_other_devices() {
    assert!(authenticators::is_authenticator(FIDO));
    assert!(!authenticators::is_authenticator(KEYBOARD));
    assert!(!authenticators::is_authenticator(&[]));
    // A later Usage Page item does not hide the FIDO one.
    let mut later = FIDO.to_vec();
    later.splice(FIDO.len() - 1..FIDO.len() - 1, [0x05, 0x01]);
    assert!(authenticators::is_authenticator(&later));
    // The FIDO page as a 4-byte Usage Page item.
    let mut wide = vec![0x07, 0xD0, 0xF1, 0x00, 0x00];
    wide.extend_from_slice(&FIDO[3..]);
    assert!(authenticators::is_authenticator(&wide));
    // A 4-byte Usage naming the FIDO page in its upper half.
    assert!(authenticators::is_authenticator(&[
        0x0B, 0x01, 0x00, 0xD0, 0xF1
    ]));
    // An item whose data runs past the end ends the walk.
    assert!(!authenticators::is_authenticator(&FIDO[..2]));
}

#[test]
fn attached_authenticators_are_counted_from_the_hidraw_class() {
    let directory = Directory::new("settings-security-keys-class");
    hidraw(&directory, "class", "hidraw0", KEYBOARD);
    hidraw(&directory, "class", "hidraw1", FIDO);
    // A descriptor that cannot be read may be an authenticator's.
    std::fs::create_dir_all(directory.join("class/hidraw2/device/report_descriptor")).unwrap();
    // A device that left: its entry stays a moment without its folder.
    std::fs::create_dir_all(directory.join("class/hidraw3")).unwrap();
    hidraw(&directory, "class", "other0", FIDO);
    assert_eq!(
        authenticators::attached(&directory.join("class")).unwrap(),
        Seen::Authenticators(2)
    );
    assert_eq!(
        authenticators::attached(&directory.join("no-class")).unwrap(),
        Seen::Authenticators(0)
    );
}

#[test]
fn a_present_device_without_a_descriptor_is_refused_rather_than_guessed() {
    let directory = Directory::new("settings-security-keys-unknown");
    hidraw(&directory, "class", "hidraw0", FIDO);
    std::fs::create_dir_all(directory.join("class/hidraw1/device")).unwrap();
    std::fs::create_dir_all(directory.join("alone/hidraw1/device")).unwrap();
    let program = directory.join("pamu2fcfg");
    for class in ["class", "alone"] {
        let class = directory.join(class);
        assert_eq!(authenticators::attached(&class).unwrap(), Seen::Unknown);
        // `Missing` would mean it tried to run the program.
        assert_eq!(ask(&program, &class), Answer::Unchecked);
    }
}

#[test]
fn a_key_plugged_in_before_register_is_refused_and_pamu2fcfg_never_runs() {
    let directory = Directory::new("settings-security-keys-before");
    hidraw(&directory, "class", "hidraw0", FIDO);
    std::fs::create_dir_all(directory.join("empty")).unwrap();
    let program = directory.join("pamu2fcfg");
    // `Missing` would mean it tried to run the program.
    assert_eq!(ask(&program, &directory.join("class")), Answer::Attached(1));
    assert_eq!(ask(&program, &directory.join("empty")), Answer::Missing);
}

#[test]
fn a_credential_is_kept_only_when_at_most_one_key_is_plugged_in_at_the_end() {
    for (keys, expected) in [
        (2, Answer::Attached(2)),
        (1, Answer::Credential(FIRST.into())),
    ] {
        let directory = Directory::new("settings-security-keys-after");
        let class = directory.join("class");
        std::fs::create_dir_all(&class).unwrap();
        let plugged: String = (0..keys)
            .map(|number| {
                format!(
                    "d='{}/hidraw{number}/device'; mkdir -p \"$d\"\nprintf '\\006\\320\\361' > \"$d/report_descriptor.new\" && mv -- \"$d/report_descriptor.new\" \"$d/report_descriptor\"\n",
                    class.display()
                )
            })
            .collect();
        let program = directory.join("pamu2fcfg");
        write_fake(&program, &format!("{plugged}echo ':{FIRST}'"));
        // The program has ended before Settings counts again.
        assert_eq!(ask(&program, &class), expected, "{keys} keys");
    }
}

struct Answered(Answer);

impl Job for Answered {
    fn is_finished(&self) -> bool {
        true
    }
    fn join(self: Box<Self>) -> Answer {
        self.0
    }
}

struct Held {
    answer: Arc<Mutex<Option<Answer>>>,
}

impl Job for Held {
    fn is_finished(&self) -> bool {
        self.answer.lock().unwrap().is_some()
    }
    fn join(self: Box<Self>) -> Answer {
        self.answer.lock().unwrap().take().unwrap()
    }
}

fn page(directory: &Directory, answer: Answer) -> SecurityKeys {
    let answer = Mutex::new(Some(answer));
    SecurityKeys::with(
        places(directory),
        Box::new(move |_, _| {
            let answer = answer.lock().unwrap().take()?;
            Some(Box::new(Answered(answer)) as Box<dyn Job>)
        }),
    )
}

fn places(directory: &Directory) -> Places {
    Places {
        file: Some(key_file(directory)),
        user: Some("alice".into()),
        program: directory.join("pamu2fcfg"),
    }
}

fn press(page: &mut SecurityKeys, id: &str) {
    page.action(Action::Activate {
        id: id.into(),
        fields: BTreeMap::new(),
    });
}

fn label<'a>(view: &'a View, id: &str) -> &'a str {
    &view.rows.iter().find(|row| row.id == id).unwrap().label
}

fn enabled(view: &View, id: &str) -> bool {
    view.rows.iter().find(|row| row.id == id).unwrap().enabled
}

#[test]
fn a_touched_key_is_added_to_the_accounts_line_and_counted() {
    let directory = Directory::new("settings-security-keys-page");
    directory.write("config/Yubico/u2f_keys", format!("bob:{SECOND}\n"));
    let mut page = page(&directory, Answer::Credential(FIRST.into()));
    page.refresh();
    let view = page.view();
    assert_eq!(
        label(&view, "keys:count"),
        text("No security key is registered.")
    );
    assert!(enabled(&view, "register"));
    assert!(!enabled(&view, "remove"));
    assert!(!enabled(&view, "cancel"));

    press(&mut page, "register");
    let view = page.view();
    assert_eq!(view.notice, None);
    assert_eq!(page.refresh_within(), None);
    assert_eq!(
        contents(&key_file(&directory)),
        format!("bob:{SECOND}\nalice:{FIRST}\n")
    );
    assert_eq!(
        label(&view, "keys:count"),
        crate::service_locale::plural("security.key.count", 1, &[("count", "1")])
    );
    assert!(enabled(&view, "remove"));
}

#[test]
fn a_failed_or_late_registration_says_why_and_adds_nothing() {
    for (answer, notice) in [
        (
            Answer::Failed(String::new()),
            "The security key could not be registered. Press Register a security key, plug in your key right away, then touch it. You have 60 seconds in all.",
        ),
        (
            Answer::Unchecked,
            "Settings could not check which plugged-in devices are security keys, so nothing was registered. Press Register a security key again. If this message comes back, Settings cannot register security keys on this computer.",
        ),
        (
            Answer::TimedOut,
            "No security key was touched within 60 seconds. Try again.",
        ),
        (
            Answer::Missing,
            "Registering a security key needs the pamu2fcfg program. Install it from your system's packages.",
        ),
        (
            Answer::Unexpected,
            "pamu2fcfg answered in a way SeedDesk does not understand.",
        ),
    ] {
        let directory = Directory::new("settings-security-keys-failure");
        let mut page = page(&directory, answer);
        page.refresh();
        press(&mut page, "register");
        let view = page.view();
        assert_eq!(view.notice.as_deref(), Some(text(notice)));
        assert_eq!(
            label(&view, "keys:count"),
            text("No security key is registered.")
        );
        assert!(!key_file(&directory).exists());
        assert!(enabled(&view, "register"), "the person may try again");
    }
}

#[test]
fn a_refusal_names_the_keys_settings_sees_and_adds_nothing() {
    let directory = Directory::new("settings-security-keys-attached");
    let mut page = page(&directory, Answer::Attached(1));
    page.refresh();
    press(&mut page, "register");
    let view = page.view();
    assert_eq!(
        view.notice,
        Some(crate::service_locale::plural(
            "security.key.attached",
            1,
            &[("count", "1")]
        ))
    );
    assert!(!key_file(&directory).exists());
    assert!(enabled(&view, "register"), "the person may try again");
}

#[test]
fn a_registration_shows_its_prompt_until_it_is_cancelled_and_then_adds_nothing() {
    let directory = Directory::new("settings-security-keys-cancel");
    let held = Arc::new(Mutex::new(None));
    let flag = Arc::new(Mutex::new(None::<Arc<AtomicBool>>));
    let mut page = SecurityKeys::with(places(&directory), {
        let held = Arc::clone(&held);
        let flag = Arc::clone(&flag);
        Box::new(move |_, cancelled| {
            *flag.lock().unwrap() = Some(cancelled);
            Some(Box::new(Held {
                answer: Arc::clone(&held),
            }) as Box<dyn Job>)
        })
    });
    page.refresh();
    press(&mut page, "register");
    let view = page.view();
    assert_eq!(
        label(&view, "progress"),
        text("Plug in your security key now, then touch it…")
    );
    assert!(enabled(&view, "cancel"));
    assert!(!enabled(&view, "register"));
    assert!(page.refresh_within().is_some());

    press(&mut page, "cancel");
    let cancelled = flag.lock().unwrap().clone().unwrap();
    assert!(cancelled.load(Ordering::Acquire));
    let view = page.view();
    assert_eq!(label(&view, "progress"), text("Stopping…"));
    assert!(!enabled(&view, "cancel"));

    // The key was touched as the cancellation arrived: it is not added.
    *held.lock().unwrap() = Some(Answer::Credential(FIRST.into()));
    page.refresh();
    let view = page.view();
    assert_eq!(view.notice, None);
    assert!(view.rows.iter().all(|row| row.id != "progress"));
    assert!(enabled(&view, "register"));
    assert_eq!(page.refresh_within(), None);
    assert!(!key_file(&directory).exists());
}

#[test]
fn remove_all_takes_out_only_this_accounts_keys() {
    let directory = Directory::new("settings-security-keys-remove-page");
    directory.write(
        "config/Yubico/u2f_keys",
        format!("alice:{FIRST}:{SECOND}\nbob:{SECOND}\n"),
    );
    let mut page = page(&directory, Answer::Failed(String::new()));
    page.refresh();
    assert_eq!(
        label(&page.view(), "keys:count"),
        crate::service_locale::plural("security.key.count", 2, &[("count", "2")])
    );
    press(&mut page, "remove:confirm");
    assert_eq!(count(&key_file(&directory)), Ok(2), "nothing was asked yet");
    press(&mut page, "remove");
    let view = page.view();
    assert!(!enabled(&view, "remove"));
    assert!(enabled(&view, "remove:confirm"));
    assert_eq!(count(&key_file(&directory)), Ok(2), "the first press asks");
    press(&mut page, "remove:keep");
    assert!(!enabled(&page.view(), "remove:confirm"));
    press(&mut page, "remove:confirm");
    assert_eq!(count(&key_file(&directory)), Ok(2), "the question ended");
    press(&mut page, "remove");
    press(&mut page, "remove:confirm");
    let view = page.view();
    assert_eq!(view.notice, None);
    assert_eq!(
        label(&view, "keys:count"),
        text("No security key is registered.")
    );
    assert!(!enabled(&view, "remove"));
    assert!(!enabled(&view, "remove:confirm"));
    assert_eq!(contents(&key_file(&directory)), format!("bob:{SECOND}\n"));
}

#[test]
fn a_linked_key_file_shows_why_the_page_leaves_it_alone() {
    let directory = Directory::new("settings-security-keys-link-page");
    directory.write("elsewhere", format!("alice:{FIRST}\n"));
    let path = key_file(&directory);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(directory.join("elsewhere"), &path).unwrap();
    let mut page = page(&directory, Answer::Credential(SECOND.into()));
    page.refresh();
    let view = page.view();
    assert_eq!(
        view.notice.as_deref(),
        Some(text(
            "The security key file is a link to another file, so Settings leaves it as it is."
        ))
    );
    assert!(!enabled(&view, "register"));
    assert!(!enabled(&view, "remove"));
    press(&mut page, "register");
    assert_eq!(
        contents(&directory.join("elsewhere")),
        format!("alice:{FIRST}\n")
    );
}

const THIRD: &str = "S2V5VGhyZWU=,cHVibGljMw==,es256,+presence";

#[test]
fn one_key_leaves_its_line_and_every_other_line_as_they_were() {
    let directory = Directory::new("settings-security-keys-one");
    let path = key_file(&directory);
    file::write(
        &path,
        &format!("bob:{SECOND}\nalice:{FIRST}:{SECOND}:{THIRD}\nalice:{SECOND}\n"),
    )
    .unwrap();
    let keys = file::keys(&path, "alice").unwrap();
    assert_eq!(keys.len(), 3);
    file::remove_key(&path, "alice", keys[1].identity()).unwrap();
    let kept = format!("bob:{SECOND}\nalice:{FIRST}:{THIRD}\nalice:{SECOND}\n");
    assert_eq!(contents(&path), kept);
    assert_eq!(
        file::keys(&path, "alice").unwrap(),
        [keys[0].clone(), keys[2].clone()],
        "a key keeps its identity wherever it stands"
    );
    file::remove_key(&path, "alice", keys[1].identity()).unwrap();
    assert_eq!(contents(&path), kept, "a key that is gone changes nothing");
    // The later line, which pam_u2f did not read, does not come into force.
    file::remove_key(&path, "alice", keys[0].identity()).unwrap();
    file::remove_key(&path, "alice", keys[2].identity()).unwrap();
    assert_eq!(contents(&path), format!("bob:{SECOND}\n"));
}

#[test]
fn each_key_is_listed_by_a_code_and_removed_by_its_identity() {
    let directory = Directory::new("settings-security-keys-list");
    let path = key_file(&directory);
    file::write(&path, &format!("alice:{FIRST}:{SECOND}\n")).unwrap();
    let keys = file::keys(&path, "alice").unwrap();
    let mut page = page(&directory, Answer::Failed(String::new()));
    page.refresh();
    let button = |key: &file::Key| format!("remove-key:{}", key.identity());
    let view = page.view();
    for (key, number) in keys.iter().zip(1..) {
        let shown = label(&view, &button(key));
        assert_eq!(
            shown,
            format!("Remove security key {number} ({})", key.code())
        );
        assert!(!shown.contains("S2V5"), "the credential is not shown");
    }
    // Another program put a key first meanwhile: the press still means the key it was made on.
    file::write(&path, &format!("alice:{THIRD}:{FIRST}:{SECOND}\n")).unwrap();
    press(&mut page, &button(&keys[0]));
    assert_eq!(contents(&path), format!("alice:{THIRD}:{SECOND}\n"));
    press(&mut page, &button(&keys[0]));
    assert_eq!(contents(&path), format!("alice:{THIRD}:{SECOND}\n"));
    assert_eq!(page.view().notice, None);
}

#[test]
fn an_unreadable_key_file_can_be_read_again() {
    let directory = Directory::new("settings-security-keys-again");
    let path = key_file(&directory);
    std::fs::create_dir_all(&path).unwrap();
    let mut page = page(&directory, Answer::Failed(String::new()));
    page.refresh();
    let view = page.view();
    assert!(view.notice.is_some());
    assert!(!enabled(&view, "register"));
    assert!(enabled(&view, "read-again"));
    press(&mut page, "read-again");
    assert!(page.view().notice.is_some(), "it still cannot be read");
    std::fs::remove_dir(&path).unwrap();
    press(&mut page, "read-again");
    let view = page.view();
    assert_eq!(view.notice, None);
    assert!(enabled(&view, "register"));
}

#[test]
fn the_page_says_to_unplug_every_key_before_register() {
    let directory = Directory::new("settings-security-keys-unplug");
    let page = page(&directory, Answer::Failed(String::new()));
    let view = page.view();
    let at = |id: &str| view.rows.iter().position(|row| row.id == id).unwrap();
    assert!(label(&view, "unplug").contains("unplug every security key"));
    assert!(at("unplug") < at("register"));
}

#[test]
fn what_pamu2fcfg_says_went_wrong_is_kept_short_and_shown() {
    let directory = Directory::new("settings-security-keys-said");
    let class = directory.join("no-class");
    let program = directory.join("pamu2fcfg");
    write_fake(
        &program,
        "printf 'waiting\\r\\nerror: \\033 FIDO_ERR_PIN_REQUIRED\\n' >&2; exit 1",
    );
    let answer = ask(&program, &class);
    assert_eq!(
        answer,
        Answer::Failed("waiting error: FIDO_ERR_PIN_REQUIRED".into())
    );
    let mut page = page(&directory, answer);
    page.refresh();
    press(&mut page, "register");
    let notice = page.view().notice.unwrap();
    assert!(notice.ends_with("\npamu2fcfg said: waiting error: FIDO_ERR_PIN_REQUIRED"));

    // More than is kept neither blocks the program nor reaches the page whole.
    write_fake(
        &program,
        "i=0; while [ $i -lt 2000 ]; do echo complaint$i >&2; i=$((i+1)); done; exit 1",
    );
    let Answer::Failed(said) = ask(&program, &class) else {
        panic!("the program failed");
    };
    assert!(said.starts_with('…') && said.contains("complaint"));
    assert!(said.chars().count() <= 301, "{said}");
}
