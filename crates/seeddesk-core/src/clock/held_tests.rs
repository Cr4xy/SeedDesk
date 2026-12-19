use super::*;

use std::os::unix::fs::PermissionsExt;

/// The real instant a test starts its own timeline from: only an anchor,
/// every later instant is this plus an injected duration.
fn anchor() -> Instant {
    crate::clock::measurement()
}

/// A guest's two keys in a directory of the test's own: a kernel command
/// line, and a `/run` holding the clock's directory, all the test user's,
/// which stands for root here.
struct Guest {
    root: tempfile::TempDir,
}

const SUPERVISION: &str = "account_broker.supervision";

impl Guest {
    fn new(command_line: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("proc")).unwrap();
        seeddesk_atomic_file::write(root.path().join("proc/cmdline"), command_line).unwrap();
        let run = root.path().join("run");
        std::fs::create_dir(&run).unwrap();
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self { root }
    }

    fn allowed() -> Self {
        Self::new(&format!(
            "BOOT_IMAGE=/vmlinuz root=/dev/vda1 ro {KERNEL_WORD} quiet\n"
        ))
    }

    fn run(&self) -> PathBuf {
        self.root.path().join("run")
    }

    fn directory(&self) -> PathBuf {
        self.run().join(DIRECTORY)
    }

    fn file(&self) -> PathBuf {
        self.directory().join(FILE)
    }

    fn write(&self, text: &str) {
        use std::io::Write;
        if !self.directory().exists() {
            std::fs::create_dir(self.directory()).unwrap();
            std::fs::set_permissions(self.directory(), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        let mut replacing = seeddesk_atomic_file::Replacing::create(self.file()).unwrap();
        replacing.write_all(text.as_bytes()).unwrap();
        replacing
            .commit_with_permissions(std::fs::Permissions::from_mode(0o644))
            .unwrap();
    }

    fn keys(&self, owner: u32) -> Keys {
        Keys {
            proc: self.root.path().join("proc"),
            procfs: false,
            run: self.run(),
            owner,
        }
    }

    /// The guest's switch, read at every look, with the test user as root.
    fn switch(&self) -> Switch {
        Switch::new(self.keys(rustix::process::geteuid().as_raw()), false)
    }
}

fn refused(state: State) -> String {
    match state {
        State::Refused(why) => why,
        other => panic!("expected a refused clock, got {other:?}"),
    }
}

#[test]
fn the_clock_stays_off_without_the_kernel_word_even_with_a_valid_file() {
    for line in [
        "BOOT_IMAGE=/vmlinuz root=/dev/vda1 ro quiet\n",
        "root=/dev/vda1 seeddesk.test_clock=allowedx\n",
        "root=/dev/vda1 seeddesk.test_clock=1\n",
        "root=/dev/vda1 xseeddesk.test_clock=allowed\n",
        "",
    ] {
        let guest = Guest::new(line);
        guest.write(&format!(
            "hold {SUPERVISION}\nadvance {SUPERVISION} 31000\n"
        ));
        let switch = guest.switch();
        assert_eq!(switch.state(), State::NotAllowed, "{line:?}");
        assert_eq!(switch.now_at(SUPERVISION, anchor()), None, "{line:?}");
        assert!(!switch.holds(SUPERVISION));
        assert!(switch.moves().is_none());
        let lasting: &'static Switch = Box::leak(Box::new(guest.switch()));
        assert!(HeldWait::start_in(lasting, SUPERVISION).number.is_none());
    }
    let guest = Guest::allowed();
    guest.write(&format!("hold {SUPERVISION}\n"));
    std::fs::remove_file(guest.root.path().join("proc/cmdline")).unwrap();
    assert_eq!(guest.switch().state(), State::NotAllowed);
}

#[test]
fn the_word_is_read_once_per_process() {
    let guest = Guest::allowed();
    guest.write(&format!("hold {SUPERVISION}\n"));
    let switch = guest.switch();
    assert!(switch.state().is_on());
    // A process that started with the word keeps it; one without it never
    // gains it, whatever the file later says.
    seeddesk_atomic_file::write(guest.root.path().join("proc/cmdline"), "root=/dev/vda1\n")
        .unwrap();
    assert!(switch.state().is_on());
    let without = Guest::new("root=/dev/vda1\n");
    let switch = without.switch();
    assert_eq!(switch.state(), State::NotAllowed);
    seeddesk_atomic_file::write(without.root.path().join("proc/cmdline"), KERNEL_WORD).unwrap();
    without.write(&format!("hold {SUPERVISION}\n"));
    assert_eq!(switch.state(), State::NotAllowed);
}

/// Every variable a party that can only set the environment would try,
/// in a process of its own whose kernel command line, like every test
/// machine's, lacks the word: the clock stays off.
#[test]
fn an_environment_variable_alone_never_switches_it_on() {
    const TEST: &str = "clock::held::tests::an_environment_variable_alone_never_switches_it_on";
    if std::env::var_os("SEEDDESK_HELD_CLOCK_CHILD").is_none() {
        let guest = Guest::allowed();
        guest.write("hold login.*\nhold account_broker.supervision\nadvance login.* 31000\n");
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--test-threads=1"])
            .env("SEEDDESK_HELD_CLOCK_CHILD", "1")
            .env("SEEDDESK_TEST_CLOCK", guest.file())
            .env("SEEDDESK_TEST_CLOCK_DIRECTORY", guest.directory())
            .env("SEEDDESK_KERNEL_COMMAND_LINE", KERNEL_WORD)
            .env("seeddesk.test_clock", "allowed")
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let report = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && report.contains("1 passed"),
            "{report}"
        );
        return;
    }
    let command_line = std::fs::read_to_string("/proc/cmdline").unwrap();
    assert!(
        !command_line
            .split_ascii_whitespace()
            .any(|word| word == KERNEL_WORD),
        "this test needs a machine without the word"
    );
    assert_eq!(state(), State::NotAllowed);
    assert_eq!(now(SUPERVISION), None);
    assert!(!holds(SUPERVISION));
    assert!(moves().is_none());
}

#[test]
fn a_clock_whose_run_directory_or_its_own_directory_is_not_roots_is_refused() {
    let guest = Guest::allowed();
    guest.write(&format!("hold {SUPERVISION}\n"));
    // Root here is a user who owns none of the guest's files.
    let switch = Switch::new(
        guest.keys(rustix::process::geteuid().as_raw().wrapping_add(1)),
        false,
    );
    assert!(refused(switch.state()).contains("not root"));
    assert_eq!(switch.now_at(SUPERVISION, anchor()), None);
}

#[test]
fn a_directory_or_file_owned_by_anyone_but_root_is_refused() {
    let guest = Guest::allowed();
    guest.write(&format!("hold {SUPERVISION}\n"));
    let me = rustix::process::geteuid().as_raw();
    let other = me.wrapping_add(1);
    let open = |path: &Path, flags: OFlags| {
        rustix::fs::open(path, flags | OFlags::CLOEXEC, Mode::empty()).unwrap()
    };
    let directory = open(&guest.directory(), OFlags::RDONLY | OFlags::DIRECTORY);
    let file = open(&guest.file(), OFlags::RDONLY);
    assert!(admit("d", &directory, FileType::Directory, me).is_ok());
    assert!(admit("f", &file, FileType::RegularFile, me).is_ok());
    assert!(admit("d", &directory, FileType::Directory, other)
        .unwrap_err()
        .contains("not root"));
    assert!(admit("f", &file, FileType::RegularFile, other)
        .unwrap_err()
        .contains("not root"));
    assert!(admit("f", &directory, FileType::RegularFile, me)
        .unwrap_err()
        .contains("not a regular file"));
    assert!(admit("d", &file, FileType::Directory, me)
        .unwrap_err()
        .contains("not a directory"));
}

#[test]
fn a_clock_file_writable_by_its_group_or_others_is_refused() {
    for mode in [0o664, 0o646, 0o666] {
        let guest = Guest::allowed();
        guest.write(&format!("hold {SUPERVISION}\n"));
        std::fs::set_permissions(guest.file(), std::fs::Permissions::from_mode(mode)).unwrap();
        let switch = guest.switch();
        assert!(refused(switch.state()).contains("writable"), "{mode:o}");
        assert_eq!(switch.now_at(SUPERVISION, anchor()), None);
    }
}

#[test]
fn a_clock_directory_or_run_writable_by_its_group_or_others_is_refused() {
    for (which, mode) in [(0, 0o775), (0, 0o757), (1, 0o775), (1, 0o1777)] {
        let guest = Guest::allowed();
        guest.write(&format!("hold {SUPERVISION}\n"));
        let path = if which == 0 {
            guest.directory()
        } else {
            guest.run()
        };
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        let switch = guest.switch();
        assert!(
            refused(switch.state()).contains("writable"),
            "{path:?} {mode:o}"
        );
        assert_eq!(switch.now_at(SUPERVISION, anchor()), None);
    }
}

#[test]
fn a_clock_file_that_is_a_link_is_refused() {
    let guest = Guest::allowed();
    guest.write(&format!("hold {SUPERVISION}\n"));
    let elsewhere = guest.root.path().join("elsewhere");
    std::fs::rename(guest.file(), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, guest.file()).unwrap();
    let switch = guest.switch();
    assert!(refused(switch.state()).contains("link"));
    assert_eq!(switch.now_at(SUPERVISION, anchor()), None);
}

#[test]
fn a_clock_directory_that_is_a_link_is_refused() {
    let guest = Guest::allowed();
    guest.write(&format!("hold {SUPERVISION}\n"));
    let elsewhere = guest.root.path().join("elsewhere");
    std::fs::rename(guest.directory(), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, guest.directory()).unwrap();
    let switch = guest.switch();
    assert!(refused(switch.state()).contains("link"));
    assert_eq!(switch.now_at(SUPERVISION, anchor()), None);
}

#[test]
fn a_file_that_is_not_rules_or_too_large_is_refused() {
    for text in [
        "hold\n",
        "hold Account\n",
        "hold a b\n",
        "advance account_broker.supervision soon\n",
        "advance account_broker.supervision -5\n",
        "freeze account_broker.supervision\n",
        "hold login*\n",
        "hold\tlogin.*\n",
        "hold  login.*\n",
        "hold login.* \n",
        "hold login.*\r\n",
        "advance login.* 1e3\n",
    ] {
        let guest = Guest::allowed();
        guest.write(text);
        assert!(
            refused(guest.switch().state()).contains("not a rule"),
            "{text:?}"
        );
    }
    let guest = Guest::allowed();
    guest.write(&"# padding\n".repeat(7000));
    assert!(refused(guest.switch().state()).contains("larger"));
}

#[test]
fn without_a_file_or_directory_the_clock_is_off() {
    let guest = Guest::allowed();
    let switch = guest.switch();
    assert_eq!(switch.state(), State::Absent);
    assert_eq!(switch.now_at(SUPERVISION, anchor()), None);
    std::fs::create_dir(guest.directory()).unwrap();
    assert_eq!(switch.state(), State::Absent);
}

#[test]
fn a_held_watchdog_stands_still_while_real_time_passes() {
    let guest = Guest::allowed();
    guest.write(&format!("hold {SUPERVISION}\n"));
    let switch = guest.switch();
    let start = anchor();
    let first = switch.now_at(SUPERVISION, start).unwrap();
    for seconds in [1, 30, 600, 86_400] {
        assert_eq!(
            switch.now_at(SUPERVISION, start + Duration::from_secs(seconds)),
            Some(first)
        );
    }
    assert!(switch.holds(SUPERVISION));
}

#[test]
fn an_advance_moves_exactly_the_names_it_gives() {
    let guest = Guest::allowed();
    guest.write("hold account_broker.supervision\nhold login.*\n");
    let switch = guest.switch();
    let start = anchor();
    let supervision = switch.now_at(SUPERVISION, start).unwrap();
    let opened = switch.now_at("login.opened", start).unwrap();
    let handoff = switch.now_at("login.supervisor_handoff", start).unwrap();
    assert_eq!(switch.now_at("account_broker.other", start), None);
    assert_eq!(switch.now_at("loginx", start), None);

    guest.write(
        "hold account_broker.supervision\nhold login.*\nadvance account_broker.supervision 31000\n",
    );
    let later = start + Duration::from_secs(5);
    assert_eq!(
        switch.now_at(SUPERVISION, later),
        Some(supervision + Duration::from_secs(31))
    );
    assert_eq!(switch.now_at("login.opened", later), Some(opened));
    assert_eq!(
        switch.now_at("login.supervisor_handoff", later),
        Some(handoff)
    );

    // A family's move moves every name of it; a total moves by the difference.
    guest.write("hold account_broker.supervision\nhold login.*\nadvance account_broker.supervision 34000\nadvance login.* 2500\n");
    assert_eq!(
        switch.now_at(SUPERVISION, later),
        Some(supervision + Duration::from_secs(34))
    );
    assert_eq!(
        switch.now_at("login.opened", later),
        Some(opened + Duration::from_millis(2500))
    );
    assert_eq!(
        switch.now_at("login.supervisor_handoff", later),
        Some(handoff + Duration::from_millis(2500))
    );
}

#[test]
fn a_release_resumes_real_time_without_a_jump() {
    let guest = Guest::allowed();
    guest.write(&format!("hold {SUPERVISION}\n"));
    let switch = guest.switch();
    let start = anchor();
    let first = switch.now_at(SUPERVISION, start).unwrap();
    guest.write(&format!("hold {SUPERVISION}\nadvance {SUPERVISION} 3000\n"));
    let moved = first + Duration::from_secs(3);
    assert_eq!(
        switch.now_at(SUPERVISION, start + Duration::from_secs(100)),
        Some(moved)
    );
    // Root deletes the file: the clock resumes from where it stood.
    std::fs::remove_file(guest.file()).unwrap();
    assert_eq!(
        switch.now_at(SUPERVISION, start + Duration::from_secs(200)),
        Some(moved)
    );
    assert_eq!(
        switch.now_at(SUPERVISION, start + Duration::from_secs(210)),
        Some(moved + Duration::from_secs(10))
    );
    assert!(!switch.holds(SUPERVISION));
    // Held again, it stands still from there; a smaller total never moves
    // it back.
    guest.write(&format!("hold {SUPERVISION}\nadvance {SUPERVISION} 9000\n"));
    let again = moved + Duration::from_secs(20);
    assert_eq!(
        switch.now_at(SUPERVISION, start + Duration::from_secs(220)),
        Some(again)
    );
    guest.write(&format!("hold {SUPERVISION}\nadvance {SUPERVISION} 1000\n"));
    assert_eq!(
        switch.now_at(SUPERVISION, start + Duration::from_secs(230)),
        Some(again)
    );
    guest.write(&format!("hold {SUPERVISION}\nadvance {SUPERVISION} 4000\n"));
    assert_eq!(
        switch.now_at(SUPERVISION, start + Duration::from_secs(240)),
        Some(again + Duration::from_secs(3))
    );
}

#[test]
fn a_wait_wakes_on_a_move() {
    let guest = Guest::allowed();
    let switch = Switch::new(guest.keys(rustix::process::geteuid().as_raw()), true);
    let wake = switch.moves().expect("a watcher in a guest with the word");
    let start = anchor();
    // One write emits multiple events (dir, stage, rename), so a stale wake can remain; waiters
    // must wait, clear the wake, and then look so any write after previous still ends the wait.
    let next = |previous: Option<Instant>| loop {
        assert!(seeddesk_wait::ready(
            &*wake,
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Forever
        )
        .unwrap());
        wake.clear().unwrap();
        let seen = switch.now_at(SUPERVISION, start);
        if seen != previous {
            return seen;
        }
    };
    wake.clear().unwrap();
    assert_eq!(switch.now_at(SUPERVISION, start), None);
    guest.write(&format!("hold {SUPERVISION}\n"));
    let first = next(None).expect("the hold is seen");
    guest.write(&format!(
        "hold {SUPERVISION}\nadvance {SUPERVISION} 31000\n"
    ));
    assert_eq!(next(Some(first)), Some(first + Duration::from_secs(31)));
}

#[test]
fn a_held_wait_is_announced_from_the_first_look_that_sees_it_held() {
    let guest = Guest::allowed();
    let switch: &'static Switch = Box::leak(Box::new(guest.switch()));
    let mut supervision = HeldWait::start_in(switch, SUPERVISION);
    assert_eq!(supervision.number, None);
    guest.write("hold login.*\n");
    assert_eq!(HeldWait::start_in(switch, SUPERVISION).number, None);
    let first = HeldWait::start_in(switch, "login.opened");
    assert_eq!(first.number, Some(1));
    guest.write("hold login.*\nhold account_broker.supervision\n");
    supervision.look();
    assert_eq!(supervision.number, Some(2));
    supervision.look();
    assert_eq!(supervision.number, Some(2));
}

/// The table of files both Rust readers judge alike (`held_vectors.json`,
/// the root copy `root/spawner/held_clock_vectors.json`, kept equal by
/// tree-check); the console login's line shows for every file held by it.
#[test]
fn every_reader_judges_the_shared_vectors_alike() {
    let vectors: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("held_vectors.json")).unwrap();
    assert!(vectors.len() > 20);
    for vector in vectors {
        let text = vector["file"].as_str().unwrap();
        let verdict = match Rules::parse(text) {
            Err(_) => "refused",
            Ok(rules) if State::On(rules.clone()).is_on() => "on",
            Ok(_) => "holds nothing",
        };
        assert_eq!(verdict, vector["verdict"].as_str().unwrap(), "{text:?}");
    }
}

#[test]
fn only_the_login_limits_can_be_held() {
    for text in [
        "hold broker.generation_response\n",
        "hold mutator.*\n",
        "hold broker.*\n",
        "hold account_broker.*\n",
        "hold account_broker.crash_report\n",
        "hold login.unknown\n",
        "hold login.*\nadvance broker.generation_response 5\n",
    ] {
        let guest = Guest::allowed();
        guest.write(text);
        assert!(
            refused(guest.switch().state()).contains("not a rule"),
            "{text:?}"
        );
    }
    let rules = Rules::parse("hold login.*\n").unwrap();
    assert_eq!(rules.held("login.cleanup"), Some(Duration::ZERO));
    assert_eq!(rules.held("login.something_new"), None);
    assert_eq!(rules.held(SUPERVISION), None);
}

#[test]
fn a_move_too_large_to_state_fails_closed() {
    // Lines of the largest number a u64 states would overflow an instant:
    // each is refused, and so is any move above an hour.
    for text in [
        "hold login.*\nadvance login.* 18446744073709551615\n",
        "hold login.*\nadvance login.* 3600001\n",
        "hold login.*\nadvance login.* 00000001\n",
    ] {
        assert!(Rules::parse(text).is_err(), "{text:?}");
    }
    // The largest allowed file sums far below an overflow, and the clock it
    // states fits an instant.
    let text = "hold login.*\n".to_owned() + &"advance login.* 3600000\n".repeat(2700);
    let guest = Guest::allowed();
    guest.write(&text);
    let switch = guest.switch();
    let start = anchor();
    assert!(switch.now_at("login.opened", start).unwrap() >= start);
}

#[test]
fn a_clock_root_could_read_but_the_account_could_not_is_off_for_everyone() {
    for (which, mode) in [(0, 0o600), (0, 0o640), (1, 0o700), (1, 0o711), (2, 0o700)] {
        let guest = Guest::allowed();
        guest.write(&format!("hold {SUPERVISION}\n"));
        let path = [guest.file(), guest.directory(), guest.run()][which].clone();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        let switch = guest.switch();
        assert!(
            refused(switch.state()).contains("not readable by others"),
            "{path:?} {mode:o}"
        );
        assert_eq!(switch.now_at(SUPERVISION, anchor()), None);
    }
}

#[test]
fn the_word_counts_only_from_procfs_s_own_cmdline() {
    assert!(command_line(Path::new("/proc"), true).is_ok());
    let guest = Guest::allowed();
    let error = command_line(&guest.root.path().join("proc"), true).unwrap_err();
    assert!(error.contains("not procfs"), "{error}");
    let linked = Guest::allowed();
    let proc = linked.root.path().join("proc");
    std::fs::rename(proc.join("cmdline"), linked.root.path().join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(linked.root.path().join("elsewhere"), proc.join("cmdline")).unwrap();
    assert!(command_line(&proc, false).is_err());
}

#[test]
fn the_state_says_what_is_held_in_plain_words() {
    let guest = Guest::allowed();
    guest.write(
        "hold account_broker.supervision\nhold login.*\nadvance account_broker.supervision 31000\n",
    );
    let text = guest.switch().state().describe();
    assert!(
        text.starts_with("Test clock on: SeedDesk will not end a login or desktop that hangs."),
        "{text}"
    );
    assert!(text.contains("Held: account_broker.supervision, login.*; moved: account_broker.supervision by 31000 ms."), "{text}");
    assert!(State::NotAllowed.describe().starts_with("Test clock off"));
}

#[test]
fn a_move_made_before_a_process_first_sees_the_hold_counts_in_full() {
    let guest = Guest::allowed();
    let switch = guest.switch();
    let start = anchor();
    assert_eq!(switch.now_at(SUPERVISION, start), None);
    guest.write(&format!(
        "hold {SUPERVISION}\nadvance {SUPERVISION} 31000\n"
    ));
    assert_eq!(
        switch.now_at(SUPERVISION, start),
        Some(start + Duration::from_secs(31))
    );
    assert_eq!(
        switch.now_at(SUPERVISION, start + Duration::from_secs(60)),
        Some(start + Duration::from_secs(31))
    );
}

#[test]
fn only_procfs_s_own_root_holds_the_kernel_s_cmdline() {
    // A process's own directory is procfs too and its cmdline lies on the
    // same mount: bound over /proc, it would carry any argv's words.
    let error = command_line(Path::new("/proc/self"), true).unwrap_err();
    assert!(error.contains("not the root of procfs"), "{error}");
    assert!(command_line(Path::new("/proc"), true).is_ok());
}

#[test]
fn a_held_bound_looks_again_on_a_real_cadence_while_its_clock_stands() {
    let deadline = anchor() + Duration::from_secs(30);
    let just_before = deadline - Duration::from_micros(500);
    assert_eq!(
        super::super::standing_remaining(deadline, deadline, true),
        None
    );
    // Just before it, standing: the next look is a real cadence away, not a
    // near-spin on the half millisecond left.
    assert_eq!(
        super::super::standing_remaining(deadline, just_before, true),
        Some(super::super::STANDING_LOOK)
    );
    assert_eq!(
        super::super::standing_remaining(deadline, just_before, false),
        Some(Duration::from_micros(500))
    );
    assert_eq!(
        super::super::standing_remaining(deadline, deadline + Duration::from_millis(1), false),
        None
    );
}

#[test]
fn the_notice_tells_how_the_clock_goes_off() {
    let notice = switch_off_notice();
    assert!(
        notice.contains("deletes /run/seeddesk-test-clock/clock"),
        "{notice}"
    );
    assert!(notice.contains("or the machine restarts"), "{notice}");
}
