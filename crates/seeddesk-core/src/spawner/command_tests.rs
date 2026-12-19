use super::*;
use std::{
    fs::OpenOptions,
    io::{Read, Seek},
    os::{fd::FromRawFd, unix::fs::MetadataExt},
};

fn moved_to(fd: BorrowedFd<'_>, at: RawFd) -> OwnedFd {
    let copy = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, at) };
    assert!(copy >= at, "{}", io::Error::last_os_error());
    unsafe { OwnedFd::from_raw_fd(copy) }
}

/// An empty stand-in for a launch group's `cgroup.procs`: joining it writes
/// the child's "0".
fn stand_in_group(directory: &Path) -> (PathBuf, OwnedFd) {
    let procs = directory.join("cgroup.procs");
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&procs)
        .unwrap();
    (procs, file.into())
}

#[test]
fn a_descriptor_program_at_a_slots_own_number_still_starts() {
    // The cooperation helper's retained image once sat at the control
    // socket's slot: placing the socket replaced the image before exec
    // looked it up, and exec failed with EACCES.
    let image = File::open("/bin/true").unwrap();
    let image = moved_to(image.as_fd(), Slot::COOPERATION_CONTROL.number());
    let (_reader, writer) = std::io::pipe().unwrap();
    let mut launch = ChildCommand::new(Program::Borrowed(image.as_fd()));
    launch.inherit(writer.as_fd(), Slot::COOPERATION_CONTROL);
    let directory = tempfile::tempdir().unwrap();
    let (procs, group) = stand_in_group(directory.path());
    let prepared = Prepared::new(&launch, Some((group.as_fd(), &procs))).unwrap();
    let copy = prepared._program_copy.as_ref().unwrap().as_raw_fd();
    assert!(copy >= SPAWNER_PRIVATE_FLOOR);
    assert_eq!(
        prepared.command.get_program(),
        in_process_path(copy).as_os_str()
    );
    let mut child = prepared.spawn().unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(std::fs::read(&procs).unwrap(), b"0");
}

#[test]
fn an_owned_program_descriptor_starts_the_file_it_holds() {
    let image: OwnedFd = File::open("/bin/true").unwrap().into();
    let launch = ChildCommand::new(Program::Owned(image));
    assert!(launch.program().describe().ends_with("(held open)"));
    let mut child = launch.prepare().unwrap().spawn().unwrap();
    assert!(child.wait().unwrap().success());
}

#[test]
fn inherited_descriptors_reach_their_slots_when_a_source_holds_another_target() {
    let (mut first_reader, first_writer) = std::io::pipe().unwrap();
    let (mut second_reader, second_writer) = std::io::pipe().unwrap();
    let first_writer = {
        let original = first_writer;
        moved_to(original.as_fd(), Slot::SERVICE_LAUNCH_ADMISSION.number())
    };
    let mut launch = ChildCommand::new(Program::path("/bin/sh"));
    launch
        .args(["-c", r#"printf first > "$1" && printf second > "$2""#, "sh"]) // atomic-write: exempt pipes
        .arg(ChildValue::path(Slot::COOPERATION_CONTROL))
        .arg(ChildValue::path(Slot::SERVICE_LAUNCH_ADMISSION))
        .inherit(first_writer.as_fd(), Slot::COOPERATION_CONTROL)
        .inherit(second_writer.as_fd(), Slot::SERVICE_LAUNCH_ADMISSION);
    let mut child = launch.prepare().unwrap().spawn().unwrap();
    assert!(child.wait().unwrap().success());
    drop((first_writer, second_writer));
    let mut text = String::new();
    first_reader.read_to_string(&mut text).unwrap();
    assert_eq!(text, "first");
    text.clear();
    second_reader.read_to_string(&mut text).unwrap();
    assert_eq!(text, "second");
}

#[test]
fn kept_descriptors_survive_a_named_target_that_replaces_their_source() {
    // All fixture inputs are copied clear of every slot without replacing
    // any descriptor in this parallel test process.
    let mut kept = {
        let original = tempfile::tempfile().unwrap();
        File::from(moved_to(original.as_fd(), SPAWNER_PRIVATE_FLOOR))
    };
    let mut named = {
        let original = tempfile::tempfile().unwrap();
        File::from(moved_to(original.as_fd(), SPAWNER_PRIVATE_FLOOR))
    };
    let kept_identity = kept.metadata().unwrap();
    let named_identity = named.metadata().unwrap();
    assert_ne!(
        (kept_identity.dev(), kept_identity.ino()),
        (named_identity.dev(), named_identity.ino())
    );
    let slot = SlotRange::BOUND_FILES.slot(0).unwrap();
    let mut launch = ChildCommand::new(Program::path("/usr/bin/python3"));
    launch
        .args([
            "-B",
            "-c",
            // descriptor-path: in-process this isolated child inspects only its own table.
            r#"
import os, sys
slot, kept_dev, kept_ino, named_dev, named_ino, floor = map(int, sys.argv[1:])
named = os.fstat(slot)
assert (named.st_dev, named.st_ino) == (named_dev, named_ino)
for entry in os.listdir('/proc/self/fd'):
    descriptor = int(entry)
    if descriptor < floor:
        continue
    try:
        kept = os.fstat(descriptor)
    except OSError:
        continue
    if (kept.st_dev, kept.st_ino) == (kept_dev, kept_ino):
        os.lseek(descriptor, 17, os.SEEK_SET)
        break
else:
    raise AssertionError('the original kept descriptor did not survive exec')
os.lseek(slot, 29, os.SEEK_SET)
"#,
        ])
        .arg(ChildValue::number(slot))
        .arg(kept_identity.dev().to_string())
        .arg(kept_identity.ino().to_string())
        .arg(named_identity.dev().to_string())
        .arg(named_identity.ino().to_string())
        .arg(SPAWNER_PRIVATE_FLOOR.to_string())
        .inherit(named.as_fd(), slot)
        .keep(kept.as_fd());
    let mut prepared = launch.prepare().unwrap();
    // Only the child's hook will put the kept input at this slot. Point the
    // existing private preparation record at that child's colliding source,
    // without constructing a borrow of an unrelated descriptor in the parent.
    prepared.child.as_mut().unwrap().kept[0] = slot.number();
    let kept_source = kept.as_raw_fd();
    let colliding_source = slot.number();
    // SAFETY: the private child table alone is changed. Its source was copied
    // above all slots first, and dup2 plus OS-error construction are async-signal-safe.
    unsafe {
        prepared.command().pre_exec(move || {
            if libc::dup2(kept_source, colliding_source) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let output = prepared.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    drop(launch);
    // The child must share each original open-file description, not merely
    // reopen an inode with an independent offset.
    assert_eq!(kept.stream_position().unwrap(), 17);
    assert_eq!(named.stream_position().unwrap(), 29);
}

#[test]
fn a_value_naming_a_slot_renders_the_childs_number_never_the_parents() {
    let (_reader, writer) = std::io::pipe().unwrap();
    let writer = {
        let original = writer;
        moved_to(original.as_fd(), 40)
    };
    let mut launch = ChildCommand::new(Program::path("/bin/true"));
    launch
        .arg("-wm")
        .arg(ChildValue::number(Slot::X_WINDOW_MANAGER))
        .arg(ChildValue::text("rw,fd=").then(ChildValue::number(Slot::X_WINDOW_MANAGER)))
        .arg(ChildValue::device_path(Slot::X_WINDOW_MANAGER))
        .env("WAYLAND_SOCKET", ChildValue::path(Slot::X_WINDOW_MANAGER))
        .inherit(writer.as_fd(), Slot::X_WINDOW_MANAGER);
    let number = Slot::X_WINDOW_MANAGER.number();
    assert_eq!(
        launch.rendered_arguments(),
        vec![
            OsString::from("-wm"),
            number.to_string().into(),
            format!("rw,fd={number}").into(),
            format!("/dev/fd/{number}").into()
        ]
    );
    assert_eq!(
        launch.rendered_environment(),
        vec![(
            OsString::from("WAYLAND_SOCKET"),
            in_process_path(number).into_os_string()
        )]
    );
    assert!(!launch.rendered_arguments().iter().any(|argument| argument
        .as_bytes()
        .ends_with(writer.as_raw_fd().to_string().as_bytes())));
}

#[test]
fn a_slot_named_without_its_descriptor_or_handed_over_twice_is_refused() {
    let mut launch = ChildCommand::new(Program::path("/bin/true"));
    launch.env(
        "WAYLAND_SOCKET",
        ChildValue::number(Slot::WAYLAND_CONNECTION),
    );
    let error = launch.prepare().err().unwrap();
    assert!(
        error.to_string().contains("without handing it over"),
        "{error}"
    );
    let (_reader, writer) = std::io::pipe().unwrap();
    let mut launch = ChildCommand::new(Program::path("/bin/true"));
    launch
        .inherit(writer.as_fd(), Slot::WAYLAND_CONNECTION)
        .inherit(writer.as_fd(), Slot::WAYLAND_CONNECTION);
    let error = launch.prepare().err().unwrap();
    assert!(error.to_string().contains("twice"), "{error}");
}

#[test]
fn the_child_reports_the_step_it_failed_in() {
    let failure = |launch: &ChildCommand<'_>, group: Option<(BorrowedFd<'_>, &Path)>| {
        Prepared::new(launch, group)
            .unwrap()
            .spawn()
            .err()
            .unwrap()
            .to_string()
    };
    let directory = tempfile::tempdir().unwrap();
    let (procs, _) = stand_in_group(directory.path());
    let read_only: OwnedFd = File::open(&procs).unwrap().into();
    let launch = ChildCommand::new(Program::path("/bin/true"));
    let error = failure(&launch, Some((read_only.as_fd(), &procs)));
    assert!(error.contains("joining the launch group failed"), "{error}");
    assert!(
        error.contains(&format!("in {}", procs.display())),
        "{error}"
    );

    let mut launch = ChildCommand::new(Program::path("/bin/true"));
    launch.current_dir(directory.path().join("missing"));
    let error = failure(&launch, None);
    assert!(
        error.contains("entering the working directory failed"),
        "{error}"
    );

    let launch = ChildCommand::new(Program::path(&procs));
    let error = failure(&launch, None);
    assert!(error.contains("executing the program failed"), "{error}");
    assert!(error.contains(&procs.display().to_string()), "{error}");
}

#[test]
fn admitted_barrier_runs_after_group_join_and_before_slot_placement() {
    let directory = tempfile::tempdir().unwrap();
    let (path, procs) = stand_in_group(directory.path());
    let inspect = File::open(&path).unwrap();
    let input = {
        let original = tempfile::tempfile().unwrap();
        moved_to(original.as_fd(), SPAWNER_PRIVATE_FLOOR)
    };
    let identity = File::from(input.try_clone().unwrap()).metadata().unwrap();
    let (device, inode) = (identity.dev(), identity.ino());
    let slot = SlotRange::TEST_DESCRIPTORS.slot(0).unwrap();
    let mut launch = ChildCommand::new(Program::path("/bin/true"));
    launch.inherit(input.as_fd(), slot);
    let mut prepared = launch.prepare_in_group(procs.as_fd(), &path).unwrap();
    let group = inspect.as_raw_fd();
    let target = slot.number();
    // SAFETY: only pread/fcntl on live descriptors and stack buffers.
    unsafe {
        prepared.pre_exec_after_group(move || {
            let mut joined = [0u8; 1];
            if libc::pread(group, joined.as_mut_ptr().cast(), 1, 0) != 1 || joined != *b"0" {
                return Err(io::Error::from_raw_os_error(libc::EIO));
            }
            // The child has not yet placed its named descriptor.
            let mut target_identity: libc::stat = std::mem::zeroed();
            if libc::fstat(target, &mut target_identity) == 0
                && target_identity.st_dev == device
                && target_identity.st_ino == inode
            {
                return Err(io::Error::from_raw_os_error(libc::EEXIST));
            }
            Ok(())
        });
    }
    assert!(prepared.spawn().unwrap().wait().unwrap().success());
}

#[test]
fn admitted_barrier_failure_reports_its_step_and_keeps_status_for_the_parent() {
    let directory = tempfile::tempdir().unwrap();
    let (path, procs) = stand_in_group(directory.path());
    let launch = ChildCommand::new(Program::path("/bin/true"));
    let mut prepared = launch.prepare_in_group(procs.as_fd(), &path).unwrap();
    // SAFETY: constructing an errno allocates nothing after fork.
    unsafe {
        prepared.pre_exec_after_group(|| Err(io::Error::from_raw_os_error(libc::ECANCELED)));
    }
    let (mut child, failure) = prepared.spawn_retained().unwrap();
    assert!(failure
        .unwrap()
        .to_string()
        .contains("admitted execution barrier"));
    let mut status: libc::siginfo_t = unsafe { std::mem::zeroed() };
    assert_eq!(
        unsafe {
            libc::waitid(
                libc::P_PID,
                child.id(),
                &mut status,
                libc::WEXITED | libc::WNOWAIT,
            )
        },
        0
    );
    assert_eq!(unsafe { status.si_pid() }, child.id() as libc::pid_t);
    assert_eq!(child.wait().unwrap().code(), Some(127));
}

#[test]
fn retained_exec_failure_keeps_the_actual_child_wait_status() {
    let directory = tempfile::tempdir().unwrap();
    let nonprogram = directory.path().join("not-a-program");
    seeddesk_atomic_file::write(&nonprogram, b"no executable image").unwrap();
    let launch = ChildCommand::new(Program::path(&nonprogram));
    let (mut child, failure) = launch.prepare().unwrap().spawn_retained().unwrap();
    assert!(failure
        .unwrap()
        .to_string()
        .contains("executing the program failed"));
    let mut status: libc::siginfo_t = unsafe { std::mem::zeroed() };
    assert_eq!(
        unsafe {
            libc::waitid(
                libc::P_PID,
                child.id(),
                &mut status,
                libc::WEXITED | libc::WNOWAIT,
            )
        },
        0
    );
    assert_eq!(unsafe { status.si_status() }, 127);
    assert_eq!(child.wait().unwrap().code(), Some(127));
}

#[test]
fn a_child_starts_in_its_directory_or_in_the_root() {
    let directory = tempfile::tempdir().unwrap();
    let report = |launch: &mut ChildCommand<'_>| {
        launch.args(["-c", "pwd"]);
        let mut prepared = launch.prepare().unwrap();
        prepared.command().stdout(std::process::Stdio::piped());
        String::from_utf8(prepared.output().unwrap().stdout).unwrap()
    };
    let mut launch = ChildCommand::new(Program::path("/bin/sh"));
    assert_eq!(report(&mut launch), "/\n");
    let mut launch = ChildCommand::new(Program::path("/bin/sh"));
    launch.current_dir(directory.path());
    let started = std::path::PathBuf::from(report(&mut launch).trim_end());
    assert_eq!(
        std::fs::metadata(started).unwrap().ino(),
        std::fs::metadata(directory.path()).unwrap().ino()
    );
}

#[test]
fn a_prepared_command_carries_its_program_arguments_environment_and_directory() {
    let mut command = Command::new("/usr/bin/env");
    command
        .arg("-0")
        .env("KEPT", "1")
        .env("REMOVED", "2")
        .env_remove("REMOVED")
        .current_dir("/tmp");
    let launch = ChildCommand::from_command(&command);
    assert!(matches!(launch.program(), Program::Path(path) if path == Path::new("/usr/bin/env")));
    assert_eq!(launch.rendered_arguments(), vec![OsString::from("-0")]);
    assert_eq!(
        launch.rendered_environment(),
        vec![(OsString::from("KEPT"), OsString::from("1"))]
    );
    assert_eq!(launch.directory(), Some(Path::new("/tmp")));
}

#[test]
fn what_the_prepared_command_adds_reaches_the_child() {
    // A headless session's harness adds its environment and arguments to a
    // generation's prepared launch; the child must execute exactly those.
    let mut launch = ChildCommand::new(Program::path("/bin/sh"));
    launch
        .args(["-c", r#"printf '%s %s %s' "$1" "$KEPT" "$ADDED""#, "sh"])
        .env("KEPT", "kept");
    let mut prepared = launch.prepare().unwrap();
    prepared
        .command()
        .arg("added-argument")
        .env("ADDED", "added")
        .stdout(std::process::Stdio::piped());
    let output = prepared.output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"added-argument kept added");
}

#[test]
fn opened_values_keep_a_pinned_inode_through_the_preexec_barrier() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source");
    seeddesk_atomic_file::write(&source, b"original").unwrap();
    let original = File::open(&source).unwrap();
    let descriptor = ChildValue::opened_number(original.as_fd()).unwrap();
    let raw: RawFd = descriptor.render().to_str().unwrap().parse().unwrap();
    assert!(raw >= SPAWNER_PRIVATE_FLOOR);
    let mut launch = ChildCommand::new(Program::path("/bin/sh"));
    launch.args(["-c", "cat /proc/self/fd/\"$1\"", "sh"]);
    launch.arg(descriptor);
    let mut prepared = launch.prepare().unwrap();
    prepared.command().stdout(std::process::Stdio::piped());
    // A retained child may remain behind GO after all parent validation.
    seeddesk_atomic_file::write(&source, b"replacement").unwrap();
    let mut child = prepared.spawn().unwrap();
    let mut bytes = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut bytes)
        .unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(bytes, "original");
}

#[test]
fn opened_value_cannot_be_retargeted_while_the_forked_child_waits_before_exec() {
    use std::os::unix::net::UnixStream;
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source");
    seeddesk_atomic_file::write(&source, b"original").unwrap();
    let input = File::open(&source).unwrap();
    let descriptor = ChildValue::opened_number(input.as_fd()).unwrap();
    let (mut parent, child_gate) = UnixStream::pair().unwrap();
    let control = child_gate.as_raw_fd();
    let thread = std::thread::spawn(move || {
        let mut launch = ChildCommand::new(Program::path("/bin/sh"));
        launch
            .args(["-c", "cat /proc/self/fd/\"$1\"", "sh"])
            .arg(descriptor);
        let mut prepared = launch.prepare().unwrap();
        prepared.command().stdout(std::process::Stdio::piped());
        // SAFETY: preallocated gate; only read/write and errno after fork.
        unsafe {
            prepared.pre_exec_after_group(move || {
                if libc::write(control, b"R".as_ptr().cast(), 1) != 1 {
                    return Err(io::Error::last_os_error());
                }
                let mut permit = [0u8; 1];
                if libc::read(control, permit.as_mut_ptr().cast(), 1) != 1 || permit != *b"G" {
                    return Err(io::Error::from_raw_os_error(libc::ECANCELED));
                }
                Ok(())
            });
        }
        let mut child = prepared.spawn().unwrap();
        let mut bytes = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut bytes)
            .unwrap();
        assert!(child.wait().unwrap().success());
        bytes
    });
    let mut ready = [0u8; 1];
    parent.read_exact(&mut ready).unwrap();
    assert_eq!(ready, *b"R");
    seeddesk_atomic_file::write(&source, b"replacement").unwrap();
    std::io::Write::write_all(&mut parent, b"G").unwrap();
    assert_eq!(thread.join().unwrap(), "original");
}
