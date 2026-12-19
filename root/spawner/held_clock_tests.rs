use super::*;

use std::os::unix::fs::PermissionsExt;

const OPENED: &str = "login.opened";

/// A guest's two keys in a directory of the test's own, all the test user's,
/// who stands for root here.
struct Guest {
    root: tempfile::TempDir,
}

fn me() -> u32 {
    // SAFETY: geteuid reads no memory.
    unsafe { sys::geteuid() }
}

/// The real instant a test's timeline starts at: only an anchor, every later
/// instant is this plus an injected duration.
fn anchor() -> Instant {
    sys::watchdog()
}

impl Guest {
    fn new(command_line: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("proc")).unwrap();
        seeddesk_root_atomic_file::write(root.path().join("proc/cmdline"), command_line).unwrap();
        fs::create_dir(root.path().join("run")).unwrap();
        fs::set_permissions(root.path().join("run"), fs::Permissions::from_mode(0o755)).unwrap();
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
        if !self.directory().exists() {
            fs::create_dir(self.directory()).unwrap();
            fs::set_permissions(self.directory(), fs::Permissions::from_mode(0o755)).unwrap();
        }
        seeddesk_root_atomic_file::write(self.file(), text).unwrap();
        fs::set_permissions(self.file(), fs::Permissions::from_mode(0o644)).unwrap();
    }

    fn keys(&self, owner: u32) -> Keys {
        Keys {
            proc: self.root.path().join("proc"),
            procfs: false,
            run: self.run(),
            owner,
        }
    }

    fn switch(&self) -> Switch {
        Switch::new(self.keys(me()))
    }

    /// The guest's switch for the life of the test process, as a wait needs.
    fn lasting(&self) -> &'static Switch {
        Box::leak(Box::new(self.switch()))
    }

    fn allowed_with(text: &str) -> Self {
        let guest = Self::allowed();
        guest.write(text);
        guest
    }

    fn replace_with_link(&self, path: PathBuf, target_name: &str) {
        let target = self.root.path().join(target_name);
        fs::rename(&path, &target).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
    }

    #[track_caller]
    fn assert_refused(&self, expected: &str, detail: &str) {
        let switch = self.switch();
        assert!(refused(switch.state()).contains(expected), "{detail}");
        assert_eq!(switch.look_at(OPENED, anchor()), (None, false), "{detail}");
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
        guest.write(&format!("hold {OPENED}\nadvance {OPENED} 31000\n"));
        let switch = guest.switch();
        assert_eq!(switch.state(), State::NotAllowed, "{line:?}");
        assert_eq!(switch.look_at(OPENED, anchor()), (None, false), "{line:?}");
        let wait = Wait::start_in(guest.lasting(), OPENED);
        assert!(wait.number.get().is_none());
        assert!(!wait.look().1);
    }
    let guest = Guest::allowed();
    guest.write(&format!("hold {OPENED}\n"));
    fs::remove_file(guest.root.path().join("proc/cmdline")).unwrap();
    assert_eq!(guest.switch().state(), State::NotAllowed);
}

#[test]
fn the_word_is_read_once_per_process() {
    let guest = Guest::allowed();
    guest.write(&format!("hold {OPENED}\n"));
    let switch = guest.switch();
    assert!(matches!(switch.state(), State::On(_)));
    seeddesk_root_atomic_file::write(guest.root.path().join("proc/cmdline"), "root=/dev/vda1\n")
        .unwrap();
    assert!(matches!(switch.state(), State::On(_)));
    let without = Guest::new("root=/dev/vda1\n");
    let switch = without.switch();
    assert_eq!(switch.state(), State::NotAllowed);
    seeddesk_root_atomic_file::write(without.root.path().join("proc/cmdline"), KERNEL_WORD)
        .unwrap();
    without.write(&format!("hold {OPENED}\n"));
    assert_eq!(switch.state(), State::NotAllowed);
}

/// Every variable a party that can only set the environment would try,
/// in a process of its own whose kernel command line, like every test
/// machine's, lacks the word: the clock stays off.
#[test]
fn an_environment_variable_alone_never_switches_it_on() {
    const TEST: &str = "held_clock::tests::an_environment_variable_alone_never_switches_it_on";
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
    let command_line = fs::read_to_string("/proc/cmdline").unwrap();
    assert!(
        !command_line
            .split_ascii_whitespace()
            .any(|word| word == KERNEL_WORD),
        "this test needs a machine without the word"
    );
    assert_eq!(process().state(), State::NotAllowed);
    let wait = Wait::start(OPENED);
    assert!(!wait.look().1);
}

#[test]
fn a_clock_whose_run_directory_is_not_roots_is_refused() {
    let guest = Guest::allowed();
    guest.write(&format!("hold {OPENED}\n"));
    let switch = Switch::new(guest.keys(me().wrapping_add(1)));
    assert!(refused(switch.state()).contains("not root"));
    assert_eq!(switch.look_at(OPENED, anchor()), (None, false));
}

#[test]
fn a_directory_or_file_owned_by_anyone_but_root_is_refused() {
    let guest = Guest::allowed();
    guest.write(&format!("hold {OPENED}\n"));
    let directory = fs::File::open(guest.directory()).unwrap();
    let file = fs::File::open(guest.file()).unwrap();
    assert!(admit("d", &directory, true, me()).is_ok());
    assert!(admit("f", &file, false, me()).is_ok());
    assert!(admit("d", &directory, true, me().wrapping_add(1))
        .unwrap_err()
        .contains("not root"));
    assert!(admit("f", &file, false, me().wrapping_add(1))
        .unwrap_err()
        .contains("not root"));
    assert!(admit("f", &directory, false, me())
        .unwrap_err()
        .contains("not a regular file"));
    assert!(admit("d", &file, true, me())
        .unwrap_err()
        .contains("not a directory"));
}

#[test]
fn a_clock_file_writable_by_its_group_or_others_is_refused() {
    for mode in [0o664, 0o646, 0o666] {
        let guest = Guest::allowed_with(&format!("hold {OPENED}\n"));
        fs::set_permissions(guest.file(), fs::Permissions::from_mode(mode)).unwrap();
        guest.assert_refused("writable", &format!("{mode:o}"));
    }
}

#[test]
fn a_clock_directory_or_run_writable_by_its_group_or_others_is_refused() {
    for (run, mode) in [
        (false, 0o775),
        (false, 0o757),
        (true, 0o775),
        (true, 0o1777),
    ] {
        let guest = Guest::allowed_with(&format!("hold {OPENED}\n"));
        let path = if run { guest.run() } else { guest.directory() };
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        guest.assert_refused("writable", &format!("{path:?} {mode:o}"));
    }
}

#[test]
fn a_clock_file_that_is_a_link_is_refused() {
    let guest = Guest::allowed_with(&format!("hold {OPENED}\n"));
    guest.replace_with_link(guest.file(), "elsewhere");
    guest.assert_refused("link", "file link");
}

#[test]
fn a_clock_directory_or_run_that_is_a_link_is_refused() {
    let guest = Guest::allowed_with(&format!("hold {OPENED}\n"));
    guest.replace_with_link(guest.directory(), "elsewhere");
    guest.assert_refused("link", "directory link");

    let guest = Guest::allowed_with(&format!("hold {OPENED}\n"));
    guest.replace_with_link(guest.run(), "real-run");
    assert!(refused(guest.switch().state()).contains("link"));
}

#[test]
fn a_file_that_is_not_rules_or_too_large_is_refused() {
    for text in [
        "hold\n",
        "hold Login.opened\n",
        "hold a b\n",
        "advance login.opened soon\n",
        "advance login.opened -5\n",
        "freeze login.opened\n",
        "hold login*\n",
    ] {
        let guest = Guest::allowed_with(text);
        assert!(
            refused(guest.switch().state()).contains("not a rule"),
            "{text:?}"
        );
    }
    let guest = Guest::allowed_with(&"# padding\n".repeat(7000));
    assert!(refused(guest.switch().state()).contains("larger"));
}

#[test]
fn without_a_file_or_directory_the_clock_is_off() {
    let guest = Guest::allowed();
    let switch = guest.switch();
    assert_eq!(switch.state(), State::Absent);
    assert_eq!(switch.look_at(OPENED, anchor()), (None, false));
    fs::create_dir(guest.directory()).unwrap();
    assert_eq!(switch.state(), State::Absent);
}

#[test]
fn a_held_wait_stands_still_while_real_time_passes() {
    let guest = Guest::allowed();
    guest.write("hold login.*\n");
    let switch = guest.switch();
    let start = anchor();
    let (first, held) = switch.look_at(OPENED, start);
    assert!(held);
    for seconds in [1, 30, 600, 86_400] {
        assert_eq!(
            switch.look_at(OPENED, start + Duration::from_secs(seconds)),
            (first, true)
        );
    }
}

#[test]
fn an_advance_moves_exactly_the_names_it_gives() {
    let guest = Guest::allowed();
    guest.write("hold login.*\n");
    let switch = guest.switch();
    let start = anchor();
    let opened = switch.look_at(OPENED, start).0.unwrap();
    let handoff = switch.look_at("login.supervisor_handoff", start).0.unwrap();
    assert_eq!(
        switch.look_at("account_broker.supervision", start),
        (None, false)
    );
    assert_eq!(switch.look_at("loginx", start), (None, false));
    guest.write("hold login.*\nadvance login.opened 10000\n");
    let later = start + Duration::from_secs(5);
    assert_eq!(
        switch.look_at(OPENED, later),
        (Some(opened + Duration::from_secs(10)), true)
    );
    assert_eq!(
        switch.look_at("login.supervisor_handoff", later),
        (Some(handoff), true)
    );
    guest.write("hold login.*\nadvance login.opened 12000\nadvance login.* 500\n");
    assert_eq!(
        switch.look_at(OPENED, later),
        (Some(opened + Duration::from_millis(12_500)), true)
    );
    assert_eq!(
        switch.look_at("login.supervisor_handoff", later),
        (Some(handoff + Duration::from_millis(500)), true)
    );
}

#[test]
fn a_release_resumes_real_time_without_a_jump() {
    let guest = Guest::allowed();
    guest.write(&format!("hold {OPENED}\n"));
    let switch = guest.switch();
    let start = anchor();
    let first = switch.look_at(OPENED, start).0.unwrap();
    guest.write(&format!("hold {OPENED}\nadvance {OPENED} 3000\n"));
    let moved = first + Duration::from_secs(3);
    assert_eq!(
        switch.look_at(OPENED, start + Duration::from_secs(100)),
        (Some(moved), true)
    );
    fs::remove_file(guest.file()).unwrap();
    assert_eq!(
        switch.look_at(OPENED, start + Duration::from_secs(200)),
        (Some(moved), false)
    );
    assert_eq!(
        switch.look_at(OPENED, start + Duration::from_secs(210)),
        (Some(moved + Duration::from_secs(10)), false)
    );
    guest.write(&format!("hold {OPENED}\nadvance {OPENED} 9000\n"));
    let again = moved + Duration::from_secs(20);
    assert_eq!(
        switch.look_at(OPENED, start + Duration::from_secs(220)),
        (Some(again), true)
    );
    guest.write(&format!("hold {OPENED}\nadvance {OPENED} 1000\n"));
    assert_eq!(
        switch.look_at(OPENED, start + Duration::from_secs(230)),
        (Some(again), true)
    );
}

#[test]
fn a_held_wait_is_announced_and_judged_without_the_busy_machine() {
    let guest = Guest::allowed();
    let switch = guest.lasting();
    let unheld = Wait::start_in(switch, OPENED);
    assert!(unheld.number.get().is_none());
    guest.write("hold login.*\n");
    let held = Wait::start_in(switch, OPENED);
    assert_eq!(held.number.get(), Some(1));
    assert_eq!(
        Wait::start_in(switch, "login.preparation").number.get(),
        Some(2)
    );
    // A hold switched on mid-wait is announced at the wait's next look.
    assert!(unheld.look().1);
    assert_eq!(unheld.number.get(), Some(3));

    // A held login whose machine is busy all of the time: the busy counters
    // are not read, so a move of 31 s ends a patience of 30 at once.
    use super::super::free_time::{judged, Busy, Look, Patience};
    let start = held.look().0;
    let mut busy = 0;
    let mut reading = || {
        busy += 31_000_000;
        Some(Busy::of_group([busy, 0, 0, 0]))
    };
    let Look {
        at, busy: first, ..
    } = judged(held.look(), &mut reading);
    assert_eq!((at, first), (start, None));
    let mut patience = Patience::start(at, first, Duration::from_secs(30));
    guest.write("hold login.*\nadvance login.opened 31000\n");
    let Look { at, busy: now, .. } = judged(held.look(), &mut reading);
    assert_eq!(at, start + Duration::from_secs(31));
    assert!(patience.observe(at, now));
    // Not held, the same busy machine holds the wait back.
    let Look {
        at, busy: first, ..
    } = judged((start, false), &mut reading);
    let mut patience = Patience::start(at, first, Duration::from_secs(30));
    let Look { busy: now, .. } = judged((start + Duration::from_secs(31), false), &mut reading);
    assert!(!patience.observe(start + Duration::from_secs(31), now));
}

#[test]
fn a_move_made_before_a_process_first_sees_the_hold_counts_in_full() {
    let guest = Guest::allowed();
    let switch = guest.switch();
    let start = anchor();
    assert_eq!(switch.look_at(OPENED, start), (None, false));
    guest.write(&format!("hold {OPENED}\nadvance {OPENED} 31000\n"));
    assert_eq!(
        switch.look_at(OPENED, start),
        (Some(start + Duration::from_secs(31)), true)
    );
    assert_eq!(
        switch.look_at(OPENED, start + Duration::from_secs(60)),
        (Some(start + Duration::from_secs(31)), true)
    );
}

#[test]
fn a_logouts_cleanup_is_held_with_the_login_family_and_falls_back_to_real_time() {
    // The VM cases hold `login.*`: a logout's cleanup waits stand still with
    // it, so a starved guest never ends a cleanup by its wall bounds.
    let guest = Guest::allowed();
    guest.write("hold login.*\n");
    let switch = guest.switch();
    let start = anchor();
    let stood = now_in(&switch, CLEANUP, start);
    assert_eq!(
        now_in(&switch, CLEANUP, start + Duration::from_secs(600)),
        stood
    );
    // A move of the family moves it.
    guest.write("hold login.*\nadvance login.* 27000\n");
    assert_eq!(
        now_in(&switch, CLEANUP, start + Duration::from_secs(600)),
        stood + Duration::from_secs(27)
    );
    // Without a hold it is the real clock.
    let off = Guest::new("root=/dev/vda1\n").switch();
    assert_eq!(now_in(&off, CLEANUP, start), start);
}

#[test]
fn a_wait_before_a_deadline_on_a_standing_clock_ends_on_its_event_and_a_passed_one_looks_once() {
    let (reader, mut writer) = std::os::unix::net::UnixStream::pair().unwrap();
    let start = anchor();
    let deadline = start + Duration::from_secs(26);
    // The descriptor's event ends the wait while the held clock stands.
    use std::io::Write;
    writer.write_all(b"x").unwrap();
    assert!(sys::ready_before_on(&reader, deadline, counted(|_| start)).unwrap());
    // A clock already past the deadline looks once and answers at once.
    let (quiet, _keep) = std::os::unix::net::UnixStream::pair().unwrap();
    assert!(!sys::ready_before_on(&quiet, deadline, counted(|_| deadline)).unwrap());
}

/// The table of files both Rust readers judge alike (`held_clock_vectors.json`,
/// equal to core's `held_vectors.json` by tree-check).
#[test]
fn every_reader_judges_the_shared_vectors_alike() {
    let vectors: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("held_clock_vectors.json")).unwrap();
    assert!(vectors.len() > 20);
    for vector in vectors {
        let text = vector["file"].as_str().unwrap();
        let verdict = match Rules::parse(text) {
            Err(_) => "refused",
            Ok(rules) if rules.is_on() => "on",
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
        "hold account_broker.*\n",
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
    assert_eq!(rules.held(CLEANUP), Some(Duration::ZERO));
    assert_eq!(rules.held("login.something_new"), None);
    assert_eq!(rules.held("account_broker.supervision"), None);
}

#[test]
fn a_move_too_large_to_state_fails_closed() {
    for text in [
        "hold login.*\nadvance login.* 18446744073709551615\n",
        "hold login.*\nadvance login.* 3600001\n",
    ] {
        assert!(Rules::parse(text).is_err(), "{text:?}");
    }
    let text = "hold login.*\n".to_owned() + &"advance login.* 3600000\n".repeat(2700);
    let guest = Guest::allowed();
    guest.write(&text);
    let start = anchor();
    assert!(guest.switch().look_at(OPENED, start).0.unwrap() >= start);
}

#[test]
fn a_clock_root_could_read_but_the_account_could_not_is_off_for_everyone() {
    for (which, mode) in [(0, 0o600), (0, 0o640), (1, 0o700), (1, 0o711), (2, 0o700)] {
        let guest = Guest::allowed_with(&format!("hold {OPENED}\n"));
        let path = [guest.file(), guest.directory(), guest.run()][which].clone();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        guest.assert_refused("not readable by others", &format!("{path:?} {mode:o}"));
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
    fs::rename(proc.join("cmdline"), linked.root.path().join("elsewhere")).unwrap();
    std::os::unix::fs::symlink(linked.root.path().join("elsewhere"), proc.join("cmdline")).unwrap();
    assert!(command_line(&proc, false).is_err());
}

/// A clock for a wait that counts its looks and ends the test with a
/// failure when a wait looks without end: the guard that ends such a hang
/// at once, without a person.
fn counted(clock: impl Fn(u32) -> Instant) -> impl Fn() -> (Instant, bool) {
    let looks = std::cell::Cell::new(0_u32);
    move || {
        looks.set(looks.get() + 1);
        assert!(
            looks.get() < 100,
            "the wait looked at its clock without end"
        );
        (clock(looks.get()), true)
    }
}

#[test]
fn a_held_clock_standing_exactly_on_a_deadline_has_passed_it() {
    let start = anchor();
    let deadline = start + Duration::from_secs(26);
    assert_eq!(sys::left_before(deadline, deadline), None);
    assert_eq!(
        sys::left_before(deadline, deadline - Duration::from_millis(1)),
        Some(Duration::from_millis(1))
    );
    let (quiet, _keep) = std::os::unix::net::UnixStream::pair().unwrap();
    // Standing exactly on it: the wait answers at once.
    assert!(!sys::ready_before_on(&quiet, deadline, counted(|_| deadline)).unwrap());
    // Moved to land exactly on it after one look: the next look answers.
    let soon = start + Duration::from_millis(1);
    assert!(!sys::ready_before_on(
        &quiet,
        soon,
        counted(|look| if look == 1 { start } else { soon })
    )
    .unwrap());
}

#[test]
fn only_procfs_s_own_root_holds_the_kernel_s_cmdline() {
    let error = command_line(Path::new("/proc/self"), true).unwrap_err();
    assert!(error.contains("not the root of procfs"), "{error}");
    assert!(command_line(Path::new("/proc"), true).is_ok());
}

/// A wait's polls before a deadline on a scripted clock, `held` or real:
/// the timeouts it asked for, and whether it ended on its event.
fn polls(
    clock: Vec<Instant>,
    deadline: Instant,
    ready_at: Option<usize>,
    held: bool,
) -> (Vec<i32>, bool) {
    let looks = std::cell::Cell::new(0_usize);
    let mut timeouts = Vec::new();
    let ready = sys::wait_before(
        deadline,
        || {
            let look = looks.get();
            looks.set(look + 1);
            assert!(look < 100, "the wait looked at its clock without end");
            (clock[look.min(clock.len() - 1)], held)
        },
        |timeout| {
            timeouts.push(timeout);
            Ok(ready_at == Some(timeouts.len()))
        },
    )
    .unwrap();
    (timeouts, ready)
}

#[test]
fn a_wait_before_a_deadline_looks_on_a_real_cadence_while_its_clock_stands() {
    let start = anchor();
    let deadline = start + Duration::from_secs(26);
    let just_before = deadline - Duration::from_micros(500);
    // Standing exactly on it: passed, no poll at all.
    assert_eq!(polls(vec![deadline], deadline, None, true), (vec![], false));
    // Standing just before it: a millisecond once, then the real cadence,
    // until a move lands on it.
    assert_eq!(
        polls(
            vec![just_before, just_before, just_before, deadline],
            deadline,
            None,
            true
        ),
        (vec![1, 1000, 1000], false)
    );
    // Without a hold, the same readings poll exactly as the base did:
    // the time left, plus a millisecond, at every look.
    assert_eq!(
        polls(
            vec![just_before, just_before, just_before, deadline],
            deadline,
            None,
            false
        ),
        (vec![1, 1, 1], false)
    );
    assert_eq!(
        polls(vec![start, start, deadline], deadline, None, false),
        (vec![26_001, 26_001], false)
    );
    // Moved onto it after one look.
    assert_eq!(
        polls(vec![start, deadline], deadline, None, true),
        (vec![26_001], false)
    );
    // Its event ends it.
    assert_eq!(
        polls(vec![start], deadline, Some(1), true),
        (vec![26_001], true)
    );
}

#[test]
fn a_held_patience_looks_on_a_real_cadence_while_its_clock_stands() {
    use super::super::free_time::{await_answer_with, Look, Patience};
    let start = anchor();
    let just_before = start + Duration::from_micros(4_999_500);
    for (held, clock, expected) in [
        // Without a hold, equal readings wait exactly what is left, as the
        // base did.
        (
            false,
            vec![just_before; 3]
                .into_iter()
                .chain([start + Duration::from_secs(5)])
                .collect::<Vec<_>>(),
            vec![
                Duration::from_secs(5),
                Duration::from_micros(500),
                Duration::from_micros(500),
                Duration::from_micros(500),
            ],
        ),
        // Held, standing just before its end: a real cadence, then moved
        // onto it.
        (
            true,
            vec![just_before; 3]
                .into_iter()
                .chain([start + Duration::from_secs(5)])
                .collect::<Vec<_>>(),
            vec![
                Duration::from_secs(5),
                Duration::from_micros(500),
                Duration::from_secs(1),
                Duration::from_secs(1),
            ],
        ),
        // Held, standing exactly on it: ended at the first look.
        (
            true,
            vec![start + Duration::from_secs(5)],
            vec![Duration::from_secs(5)],
        ),
    ] {
        let looks = std::cell::Cell::new(0_usize);
        let mut waits = Vec::new();
        let error = await_answer_with(
            -1,
            Patience::start(start, None, Duration::from_secs(5)),
            || {
                let look = looks.get();
                looks.set(look + 1);
                assert!(look < 100, "the wait looked at its clock without end");
                Look {
                    at: clock[look.min(clock.len() - 1)],
                    busy: None,
                    held,
                }
            },
            |_, wait| {
                waits.push(wait);
                Ok(false)
            },
            "a held wait",
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(waits, expected);
    }
}

#[test]
fn the_return_to_the_previous_login_asks_again_while_the_held_cleanup_stands() {
    // The seat's state is asked again on the real clock's cadence: a held
    // cleanup clock that stands never stops it asking.
    let (quiet, _keep) = std::os::unix::net::UnixStream::pair().unwrap();
    let quiet = OwnedFd::from(quiet);
    let start = anchor();
    let answers = std::cell::RefCell::new(vec![false, false, true]);
    let result = super::super::login::confirm_seat_activation_for_tests(
        start + Duration::from_secs(26),
        || start,
        || Ok(answers.borrow_mut().remove(0)),
        |until| super::super::login::wait_for_the_seat(&quiet, until),
    );
    assert!(result.is_ok(), "{result:?}");
    assert!(answers.borrow().is_empty());
}

#[test]
fn the_seat_s_cadence_and_the_dedicated_return_s_call_keep_the_base_s_bounds_without_a_hold() {
    use super::super::cleanup::return_call_bound;
    use super::super::login::seat_wait;
    let start = anchor();
    let until = start + Duration::from_millis(30);
    // Without a hold: the time left, at most 100 ms, as the base waited.
    assert_eq!(seat_wait(until, start, false), Duration::from_millis(30));
    assert_eq!(
        seat_wait(start + Duration::from_secs(5), start, false),
        Duration::from_millis(100)
    );
    assert_eq!(seat_wait(start, start, false), Duration::ZERO);
    // Held: the real cadence, whatever the standing clock says is left.
    assert_eq!(seat_wait(until, start, true), Duration::from_millis(100));
    assert_eq!(seat_wait(start, start, true), Duration::from_millis(100));
    // The dedicated-core return's call: left, at most a second, without a
    // hold; a second while held.
    assert_eq!(
        return_call_bound(Duration::from_micros(500), false),
        Duration::from_micros(500)
    );
    assert_eq!(
        return_call_bound(Duration::from_secs(3), false),
        Duration::from_secs(1)
    );
    assert_eq!(
        return_call_bound(Duration::from_micros(500), true),
        Duration::from_secs(1)
    );
}
