//! Tests of SeedTerm's pseudoterminal: the shell it starts, where that shell
//! starts, and what the terminal reports about the program in front.
use super::{
    desktop_commands, passwd_shell_of, shell_initializer, CarriedShell, Pty, FISH_PATH, POSIX_PATH,
    TERM,
};
use crate::screen::Screen;
use crate::test_support::{canonical_dir, write_executable};
use seeddesk_app_storage::test_support::Directory;
use seeddesk_wait::{ready, Interest, Process};
use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn hang_guard() -> impl Fn() -> Option<Duration> {
    let deadline = Instant::now() + Duration::from_secs(30);
    move || deadline.checked_duration_since(Instant::now())
}

fn shell(columns: u16, rows: u16) -> Pty {
    Pty::open_with(columns, rows, Some(Path::new("/")), Path::new("/bin/sh"))
        .expect("a pseudoterminal")
}

fn open_cmd(dir: Option<&Path>, args: &[&str]) -> Pty {
    let os: Vec<OsString> = args.iter().map(OsString::from).collect();
    Pty::open_command(80, 24, dir, &os).unwrap()
}

fn read_until(pty: &mut Pty, wanted: &str) -> String {
    read_until_seen(pty, wanted, 1)
}

fn read_until_seen(pty: &mut Pty, wanted: &str, times: usize) -> String {
    let bound = hang_guard();
    let (mut text, mut buf) = (String::new(), [0_u8; 4096]);
    loop {
        match pty.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                text.push_str(&String::from_utf8_lossy(&buf[..n]));
                if text.matches(wanted).count() >= times {
                    return text;
                }
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                if !ready(pty.fd(), Interest::Readable, &bound).unwrap_or(false) {
                    break;
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    text
}

#[test]
fn shell_session_io_size_env_tty_cloexec_foreground_and_exit() {
    let mut pty = shell(97, 31);
    assert!(rustix::io::fcntl_getfd(pty.fd())
        .unwrap()
        .contains(rustix::io::FdFlags::CLOEXEC));

    pty.write(b"stty size\n").unwrap();
    assert!(read_until(&mut pty, "31 97").contains("31 97"));
    pty.resize(60, 20);
    pty.write(b"stty size\n").unwrap();
    assert!(read_until(&mut pty, "20 60").contains("20 60"));

    pty.write(b"echo \"$TERM $COLORTERM\" don\"e\"\n").unwrap();
    let text = read_until(&mut pty, "done");
    assert!(
        text.contains(TERM) && text.contains("truecolor"),
        "{text:?}"
    );

    pty.write(b"echo seedterm-$((6*7))\n").unwrap();
    assert!(read_until(&mut pty, "seedterm-42").contains("seedterm-42"));

    // Shell has execed; verify it did not inherit /dev/ptmx.
    let table = format!("/proc/{}/fd", pty.child.as_ref().unwrap().id());
    let inherited: Vec<_> = std::fs::read_dir(&table)
        .unwrap()
        .flatten()
        .filter(|e| {
            std::fs::read_link(e.path()).is_ok_and(|t| t.file_name() == Some(OsStr::new("ptmx")))
        })
        .map(|e| e.file_name())
        .collect();
    assert!(
        inherited.is_empty(),
        "shell inherited master end: {inherited:?}"
    );

    pty.write(b"tty > /dev/null && echo has-a\"-terminal\"\n")
        .unwrap();
    assert!(read_until(&mut pty, "has-a-terminal").contains("has-a-terminal"));
    pty.write(b"printf 'grou''p=%s-%s grou''p-end\\n' \"$(ps -o tpgid= -p $$)\" \"$(ps -o pgid= -p $$)\"\n").unwrap();
    let text = read_until(&mut pty, "group-end");
    let (fg, sh) = reported_groups(&text).unwrap_or_else(|| panic!("no groups: {text:?}"));
    assert_eq!(fg, sh, "shell not foreground group: {text:?}");

    pty.write(b"echo seedterm-ready\n").unwrap();
    read_until(&mut pty, "seedterm-ready");
    assert_eq!(pty.foreground_program(), None);
    pty.write(b"cat\nseedterm-typed\n").unwrap();
    read_until_seen(&mut pty, "seedterm-typed", 2);
    assert_eq!(pty.foreground_program().as_deref(), Some("cat"));
    drop(pty);

    let mut exiting = shell(80, 24);
    exiting.write(b"exit 3\n").unwrap();
    let proc = Process::of_child(exiting.child.as_ref().unwrap()).unwrap();
    assert!(proc.wait(&hang_guard()).unwrap());
    assert_eq!(exiting.finished(), Some(Some(3)));
}

fn directory_of(process: impl std::fmt::Display) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{process}/cwd")).ok()
}

#[test]
fn the_working_directory_is_the_shells_and_never_where_its_program_went() {
    let (_guard, root) = canonical_dir("working-directory");
    let moved = root.join("moved here");
    let deeper = moved.join("deeper");
    std::fs::create_dir_all(&deeper).unwrap();

    let mut pty = Pty::open_with(80, 24, Some(&root), Path::new("/bin/sh")).unwrap();
    assert_eq!(pty.working_directory(), Some(root.clone()));

    pty.write(b"cd 'moved here' && printf '%s-%s\\n' seedterm moved\n")
        .unwrap();
    read_until(&mut pty, "seedterm-moved");
    assert_eq!(pty.working_directory(), Some(moved.clone()));

    pty.write(b"(cd deeper && printf '%s-%s\\n' seedterm deeper && exec sleep infinity)\n")
        .unwrap();
    read_until(&mut pty, "seedterm-deeper");
    let group = rustix::termios::tcgetpgrp(pty.fd()).unwrap();
    assert_eq!(directory_of(group.as_raw_nonzero()), Some(deeper.clone()));
    assert_eq!(pty.working_directory(), Some(moved.clone()));

    std::fs::remove_dir(&deeper).unwrap();
    std::fs::remove_dir(&moved).unwrap();
    assert_eq!(pty.working_directory(), None);
}

#[test]
fn command_pty_keeps_opening_directory_foreground_name_and_exact_argv() {
    let (_guard, root) = canonical_dir("command-directory");
    let deeper = root.join("deeper");
    std::fs::create_dir_all(&deeper).unwrap();

    let mut pty = open_cmd(
        Some(&root),
        &[
            "/bin/sh",
            "-c",
            "cd deeper && printf 'seedterm-moved\\n' && exec sleep infinity",
        ],
    );
    read_until(&mut pty, "seedterm-moved");
    assert_eq!(directory_of(pty.child.as_ref().unwrap().id()), Some(deeper));
    assert_eq!(pty.working_directory(), Some(root));
    assert!(pty.foreground_program().is_some());
    drop(pty);

    let root = Directory::new("structured-command");
    let dir = root.path.join("working directory");
    std::fs::create_dir_all(&dir).unwrap();
    let probe = root.path.join("argv probe");
    write_executable(&probe, b"#!/bin/sh\nprintf 'cwd=<%s>\\n' \"$PWD\"\nfor argument do printf 'arg=<%s>\\n' \"$argument\"; done\nprintf 'term=<%s>\\n' \"$TERM\"\n");
    let raw = ["one argument", "$HOME", "'quoted'", "a;b|c&d"];
    let mut argv = vec![probe.into_os_string()];
    argv.extend(raw.iter().map(OsString::from));
    let mut pty = Pty::open_command(80, 24, Some(&dir), &argv).unwrap();
    let text = read_until(&mut pty, "term=<xterm-256color>");
    assert!(
        text.contains(&format!("cwd=<{}>", dir.display())),
        "{text:?}"
    );
    for arg in raw {
        assert!(text.contains(&format!("arg=<{arg}>")), "{arg:?}: {text:?}");
    }
}

#[test]
fn application_commands_come_after_installed_commands_and_are_not_echoed() {
    let root = Directory::new("shell-application-commands");
    let commands = root.path.join("commands with spaces");
    write_executable(
        &commands.join("env"),
        b"#!/bin/sh\nprintf 'app-shadowed:system-ran\\n'\n",
    );
    write_executable(
        &commands.join("focus-timer"),
        b"#!/bin/sh\nprintf 'catalog-app-ran\\n'\n",
    );

    let mut pty = Pty::open_with_application_commands(
        80,
        24,
        Some(Path::new("/")),
        Path::new("/bin/sh"),
        &commands,
        None,
    )
    .unwrap();
    pty.write(b"env printf 'system%s\\n' -ran\n").unwrap();
    let text = read_until(&mut pty, "system-ran");
    assert!(
        text.contains("system-ran") && !text.contains("app-shadowed"),
        "{text:?}"
    );
    pty.write(b"focus-timer\n").unwrap();
    let text = read_until(&mut pty, "catalog-app-ran");
    assert!(
        text.contains("catalog-app-ran") && !text.contains("SEEDTERM_APPLICATION_COMMANDS"),
        "{text:?}"
    );
}

fn completed_path(path: &str, desktop: &str) -> String {
    let out = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(format!("{POSIX_PATH}printf '%s' \"$PATH\""))
        .env_clear()
        .env("PATH", path)
        .env("SEEDTERM_DESKTOP_COMMANDS", desktop)
        .env("SEEDTERM_APPLICATION_COMMANDS", "/run/app commands")
        .output()
        .expect("a POSIX shell");
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn reported_groups(text: &str) -> Option<(u32, u32)> {
    let (_, report) = text.split_once("group=")?;
    let (report, _) = report.split_once(" group-end")?;
    let (fg, sh) = report.split_once('-')?;
    let (fg, sh) = (
        fg.trim().parse::<u32>().ok()?,
        sh.trim().parse::<u32>().ok()?,
    );
    (fg > 0 && sh > 0).then_some((fg, sh))
}

#[test]
fn path_discovery_initializers_passwd_and_group_report_parsing() {
    let desktop = "/run/seeddesk/launches/1/seeddesk-commands";
    assert_eq!(
        desktop_commands(OsStr::new(&format!(
            "/home/a/.local/bin:{desktop}:/usr/bin"
        ))),
        Some(PathBuf::from(desktop))
    );
    assert_eq!(desktop_commands(OsStr::new("/usr/bin:/bin")), None);

    for sh in ["/bin/sh", "/bin/bash", "/usr/bin/zsh", "/bin/dash"] {
        assert!(
            shell_initializer(Path::new(sh)).starts_with(POSIX_PATH.as_bytes()),
            "{sh}"
        );
    }
    assert!(shell_initializer(Path::new("/usr/bin/fish")).starts_with(FISH_PATH.as_bytes()));

    assert_eq!(
        completed_path("/usr/local/bin:/usr/bin:/bin", desktop),
        format!("/usr/local/bin:/usr/bin:/bin:{desktop}:/run/app commands")
    );
    assert_eq!(
        completed_path(&format!("/home/a/bin:{desktop}:/usr/bin"), desktop),
        format!("/home/a/bin:{desktop}:/usr/bin:/run/app commands")
    );

    const GROUP_CASES: &[(&str, Option<(u32, u32)>)] = &[
        ("group=  42-  42 group-end\r\n", Some((42, 42))),
        ("$ group=  42-  42 group-end\r\n", Some((42, 42))),
        (
            "command echo\r\n$ group=  42-  42 group-end\r\n",
            Some((42, 42)),
        ),
        ("group=42-43 group-end", Some((42, 43))),
        ("group=", None),
        ("group=42-", None),
        ("group=42-42", None),
        ("group=42-42 group-en", None),
        ("group=-1-42 group-end", None),
        ("group=0-0 group-end", None),
        ("group=42-42-42 group-end", None),
    ];
    for &(input, expected) in GROUP_CASES {
        assert_eq!(reported_groups(input), expected, "{input:?}");
    }

    const PASSWD: &str = concat!(
        "root:x:0:0:root:/root:/bin/bash\n",
        "somebody:x:1000:1000:Somebody,,,:/home/somebody:/usr/bin/zsh\n",
        "nologin:x:1001:1001::/nonexistent:\n",
    );
    const PASSWD_CASES: &[(&str, &str, Option<&str>)] = &[
        (PASSWD, "1000", Some("/usr/bin/zsh")),
        (PASSWD, "0", Some("/bin/bash")),
        (PASSWD, "1001", None),
        (PASSWD, "4242", None),
        ("broken\n:::\n", "0", None),
    ];
    for &(table, uid, expected) in PASSWD_CASES {
        assert_eq!(
            passwd_shell_of(table, uid),
            expected.map(PathBuf::from),
            "uid {uid}"
        );
    }
}

#[test]
fn startup_draft_submission_prompt_gating_and_bash_prompt() {
    // Live shell startup draft is editable and only Enter submits it.
    let root = Directory::new("startup-draft");
    let draft = br#"printf seedterm-"draft"-ran"#;
    let draft_text = std::str::from_utf8(draft).unwrap();
    let mut pty = Pty::open_with_application_commands(
        80,
        24,
        Some(Path::new("/")),
        Path::new("/bin/sh"),
        &root.path,
        Some(draft),
    )
    .unwrap();
    let before = read_until(&mut pty, draft_text);
    assert!(!before.contains("seedterm-draft-ran"), "{before:?}");
    let mut screen = Screen::new(80, 24);
    screen.feed(before.as_bytes());
    assert!((0..screen.rows).any(|r| screen
        .visible_line(r)
        .is_some_and(|l| l.text(0, l.columns()).contains(draft_text))));
    pty.write(b"\n").unwrap();
    assert!(read_until(&mut pty, "seedterm-draft-ran").contains("seedterm-draft-ran"));
    drop(pty);

    // Same-thread stream fixture gates draft until marker + prompt.
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    let (master, mut slave) = UnixStream::pair().unwrap();
    master.set_nonblocking(true).unwrap();
    slave.set_nonblocking(true).unwrap();
    let mut pty = Pty {
        master: Some(master.into()),
        child: None,
        process: None,
        pid: 0,
        reaped: None,
        runs_command: false,
        opened_in: None,
        initial_input: b"prepared draft".to_vec(),
        startup_ready_matched: 0,
        startup_ready: false,
        initial_input_ready: false,
        ended: Some(None),
        group: None,
        content: None,
        sealed: None,
    };
    assert!(!pty.flush_startup_input() && !pty.accepts_input() && !pty.has_startup_write());
    let mut buf = [0; 256];
    slave.write_all(super::STARTUP_READY_SEQUENCE).unwrap();
    assert_eq!(
        pty.read(&mut buf).unwrap(),
        super::STARTUP_READY_SEQUENCE.len()
    );
    assert!(!pty.flush_startup_input());
    assert_eq!(
        slave.read(&mut buf).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    slave.write_all(b"$ ").unwrap();
    assert_eq!(pty.read(&mut buf).unwrap(), 2);
    assert!(pty.flush_startup_input() && pty.accepts_input() && !pty.has_startup_write());
    pty.write(b" typed ahead").unwrap();
    let n = slave.read(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"prepared draft typed ahead");

    // Initializing bash leaves only its ready prompt.
    let root = Directory::new("bash-startup-prompt");
    let commands = root.path.join("commands");
    write_executable(
        &commands.join("seedterm-ready"),
        b"#!/bin/sh\nprintf 'seedterm-started\\n'\n",
    );
    let bash = root.path.join("bash");
    write_executable(
        &bash,
        b"#!/bin/sh\nPS1='seedterm-prompt> '\nexport PS1\nexec /bin/bash --noprofile --norc -i\n",
    );
    let mut pty =
        Pty::open_with_application_commands(80, 24, Some(Path::new("/")), &bash, &commands, None)
            .unwrap();
    pty.write(b"seedterm-ready; read -r seedterm_wait\n")
        .unwrap();
    let text = read_until(&mut pty, "seedterm-started");
    assert!(text.contains("seedterm-started"), "{text:?}");
    let mut screen = Screen::new(80, 24);
    screen.feed(text.as_bytes());
    let visible: Vec<_> = (0..24)
        .filter_map(|r| screen.visible_line(r))
        .map(|l| l.text(0, l.columns()))
        .collect();
    assert_eq!(
        visible
            .iter()
            .filter(|l| l.contains("seedterm-prompt>"))
            .count(),
        1,
        "{visible:?}"
    );
}

struct Job(Process);
impl Drop for Job {
    fn drop(&mut self) {
        let _ = rustix::process::pidfd_send_signal(&self.0, rustix::process::Signal::KILL);
        let _ = self.0.wait(&hang_guard());
    }
}

#[test]
fn hangup_deadlines_retirement_drain_and_failed_exit_observation() {
    use super::{retirement_step, Hangup, Retirements, HANGUP_GRACE, HANGUP_RETRY};
    use rustix::process::Signal;
    use std::os::unix::process::ExitStatusExt;

    let start = Instant::now();
    let mut hangup = Hangup::new(start);
    assert_eq!(hangup.due_signal(start), None);
    assert_eq!(hangup.deadline(), Some(start + HANGUP_RETRY));
    for (at, want) in [
        (start + HANGUP_RETRY, Some(Signal::HUP)),
        (start + HANGUP_RETRY, None),
        (start + HANGUP_RETRY * 2, Some(Signal::HUP)),
        (start + HANGUP_GRACE, Some(Signal::KILL)),
        (start + HANGUP_GRACE, None),
        (start + HANGUP_GRACE * 2, None),
    ] {
        assert_eq!(hangup.due_signal(at), want);
    }
    assert_eq!(hangup.deadline(), None);

    // Final retirement drain counts worker-local shells until reaped.
    let queue = Retirements::new();
    queue.publish(Hangup::new(start));
    queue.publish(Hangup::new(start));
    let mut local = Vec::new();
    queue.take(&mut local);
    assert!(queue.waiting.lock().unwrap().is_empty() && *queue.pending.lock().unwrap() == 2);
    let status = std::process::ExitStatus::from_raw(0);
    assert_eq!(
        retirement_step(
            &mut local[0],
            start,
            Ok(true),
            || Ok(status),
            |_| panic!("signalled")
        )
        .unwrap(),
        Some(status)
    );
    local.remove(0);
    queue.completed(1);
    assert_eq!(*queue.pending.lock().unwrap(), 1);
    let mut sent = Vec::new();
    let res = retirement_step::<std::process::ExitStatus>(
        &mut local[0],
        start + HANGUP_GRACE,
        Ok(true),
        || Err(std::io::Error::other("controlled wait error")),
        |s| sent.push(s),
    );
    assert!(res.is_err() && sent == [Signal::KILL] && *queue.pending.lock().unwrap() == 1);
    assert_eq!(
        retirement_step(
            &mut local[0],
            start + HANGUP_GRACE,
            Ok(true),
            || Ok(status),
            |_| panic!("duplicate")
        )
        .unwrap(),
        Some(status)
    );
    local.clear();
    queue.completed(1);
    queue.finish();
    assert_eq!(*queue.pending.lock().unwrap(), 0);

    // Failed exit observation preserves retry and kill deadlines.
    let (mut hangup, mut sent) = (Hangup::new(start), Vec::new());
    for now in [start + HANGUP_RETRY, start + HANGUP_GRACE] {
        assert!(retirement_step::<std::process::ExitStatus>(
            &mut hangup,
            now,
            Err(std::io::Error::other("pidfd error")),
            || panic!("unobserved reaped"),
            |s| sent.push(s),
        )
        .is_err());
    }
    assert_eq!(sent, [Signal::HUP, Signal::KILL]);
}

#[test]
fn reaper_keeps_terminal_open_until_reaped_and_kills_hup_ignoring_shell() {
    let mut pty = open_cmd(None, &["/bin/sleep", "infinity"]);
    let slave = super::open_slave(pty.master.as_ref().unwrap()).unwrap();
    let mut retiring = pty.retiring_shell().unwrap();
    drop(pty);
    let write = rustix::io::write(&slave, b"hangup cleanup\n");
    let child = retiring.child.as_mut().unwrap();
    let _ = child.kill();
    child.wait().unwrap();
    assert_eq!(write, Ok(15), "terminal hung up before shell cleanup");

    let mut pty = shell(80, 24);
    pty.write(b"trap '' HUP; printf 'ready-%s\\n' ignore; exec sleep infinity\n")
        .unwrap();
    assert!(read_until(&mut pty, "ready-ignore").contains("ready-ignore"));
    let proc = Process::of_child(pty.child.as_ref().unwrap()).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    pty.reaped = Some(tx);
    drop(pty);
    rx.recv_timeout(Duration::from_secs(30))
        .expect("ignoring shell killed and reaped");
    assert!(proc.ended().unwrap());
}

#[test]
fn closing_a_terminal_lets_bash_forward_hup_and_preserves_detached_jobs() {
    for detach in ["", "disown", "disown -h"] {
        let dir = Directory::new("terminal-hangup");
        let mut pty = open_cmd(
            Some(dir.path.as_path()),
            &["/bin/bash", "--noprofile", "--norc", "-i"],
        );
        pty.write(
            format!("/bin/sh -c \"printf 'ready-%s\\\\n' jobs; exec sleep infinity\" & echo $! > job.new && mv -- job.new job; {detach}; printf 'ready-%s\\n' jobs\n")
                .replace("; ;", ";")
                .as_bytes(),
        ).unwrap();
        let ready = read_until_seen(&mut pty, "ready-jobs", 2);
        let id: u32 = std::fs::read_to_string(dir.path.join("job"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let job = Job(Process::pin(id).unwrap().expect("job exists"));
        assert_eq!(ready.matches("ready-jobs").count(), 2, "{ready:?}");
        let (tx, rx) = std::sync::mpsc::channel();
        pty.reaped = Some(tx);
        drop(pty);
        let status = rx
            .recv_timeout(Duration::from_secs(30))
            .expect("shell reaped");
        if detach.is_empty() {
            assert!(
                job.0.wait(&hang_guard()).unwrap(),
                "bash did not end job: {status:?}"
            );
        } else {
            assert!(!job.0.ended().unwrap(), "detached job was ended");
        }
    }
}

#[test]
fn tab_group_requests_differ_between_ordinary_and_agent_launches() {
    crate::tab_group::asked_for();
    let commands = Directory::new("ordinary-launch-commands");
    let _sh = Pty::open_with_application_commands(
        80,
        24,
        Some(Path::new("/")),
        Path::new("/bin/sh"),
        &commands.path,
        None,
    )
    .unwrap();
    let _cmd = open_cmd(Some(Path::new("/")), &["/bin/true"]);
    assert_eq!(crate::tab_group::asked_for(), Vec::<bool>::new());

    let agent = Pty::open_command_for(
        80,
        24,
        Some(Path::new("/")),
        &[OsString::from("/bin/true")],
        true,
    )
    .unwrap();
    assert_eq!(crate::tab_group::asked_for(), [true]);
    drop(agent);
}

#[test]
fn carried_shell_validates_state_runs_on_and_reaps_at_birthplace() {
    let mut born = open_cmd(None, &["/bin/cat"]);
    let (tx, rx) = std::sync::mpsc::channel();
    born.reaped = Some(tx);
    let (loan, mut lent) = seeddesk_app_window::hosted_content::Loan::for_test("the shell's loan");
    let mut carried = born.carry().unwrap();
    assert_eq!(carried.content, None);

    for end in 0..carried.state.len() {
        assert!(Pty::adopt(CarriedShell {
            master: carried.master.try_clone().unwrap(),
            process: carried.process.try_clone().unwrap(),
            state: carried.state[..end].to_vec(),
            content: None,
        })
        .is_err());
    }

    carried.content = Some(loan.token().to_owned());
    let mut adopted = Pty::adopt(carried).unwrap();
    born.let_go(Some(loan));
    assert!(adopted.finished().is_none() && adopted.foreground_program().is_some());
    assert_eq!(adopted.hosted_content(), Some("the shell's loan"));
    assert_eq!(
        adopted.carry().unwrap().content.as_deref(),
        Some("the shell's loan")
    );
    adopted.write(b"still here\n").unwrap();
    read_until_seen(&mut adopted, "still here", 2);

    drop(adopted);
    assert!(!rx.recv().expect("parent reaped carried shell").success());
    assert_eq!(std::io::Read::read(&mut lent, &mut [0]).unwrap(), 0);
}
