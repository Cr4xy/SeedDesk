use super::*;
use std::{
    fs::File,
    io::ErrorKind,
    process::{Output, Stdio},
};

fn run(sandbox: ToolSandbox) -> Output {
    let mut command = sandbox.command().unwrap();
    let output = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    drop(command);
    output
}

fn shell(script: &str, arguments: &[&OsStr]) -> ToolSandbox {
    let mut sandbox = ToolSandbox::new("/usr/bin/sh");
    sandbox.args(["-c", script, "sandboxed"]).args(arguments);
    sandbox
}

fn private_directory() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    directory
}

#[test]
fn the_program_sees_neither_home_nor_run_nor_its_inputs_host_path() {
    let host = private_directory();
    let source = host.path().join("chosen");
    seeddesk_atomic_file::write(&source, b"original").unwrap();
    let file = File::open(&source).unwrap();
    let output = private_directory();
    let mut sandbox = shell(
        // Every name below must be absent; the input reads only through its
        // descriptor, and only the writable directory takes a file.
        r#"for name in "$2" "$3" "$4" /run /home /root /var /etc/passwd; do
               if [ -e "$name" ]; then echo "visible: $name"; exit 1; fi
           done
           cp "$1" /output/copied"#,
        &[],
    );
    let input = sandbox.input(&file, "chosen.bin").unwrap();
    assert_eq!(input, Path::new("/input/chosen.bin"));
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute() && home != Path::new("/"))
        .unwrap_or_else(|| "/home".into());
    sandbox
        .arg(&input)
        .arg(&source)
        .arg(host.path())
        .arg(home)
        .output_directory(output.path(), "/output");
    // Replacing the name after it was handed over cannot change what the
    // program reads.
    std::fs::rename(&source, host.path().join("old")).unwrap();
    seeddesk_atomic_file::write(&source, b"replacement").unwrap();
    let ran = run(sandbox);
    assert!(
        ran.status.success(),
        "{}{}",
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&ran.stderr)
    );
    assert_eq!(
        std::fs::read(output.path().join("copied")).unwrap(),
        b"original"
    );
    drop(file);
}

/// Reopening an inherited descriptor through `/proc` would check only the
/// file's permissions on its own host mount, which the account may write. The
/// program instead gets a read-only view and no descriptor at all.
#[test]
fn the_program_can_neither_write_its_input_nor_reach_a_descriptor_of_it() {
    let host = private_directory();
    let source = host.path().join("own-video.mp4");
    seeddesk_atomic_file::write(&source, b"the person's own bytes").unwrap();
    let file = File::open(&source).unwrap();
    // descriptor-path: in-process the sandboxed shell reads its own descriptor table
    let mut sandbox = shell(
        r#"input="$1"
           [ "$(cat "$input")" = "the person's own bytes" ] || { echo unreadable; exit 1; }
           if (exec 3<>"$input") 2>/dev/null; then echo "opened for writing"; exit 1; fi
           if (true > "$input") 2>/dev/null; then echo truncated; exit 1; fi
           if (true >> "$input") 2>/dev/null; then echo "opened for appending"; exit 1; fi
           if rm -f "$input" 2>/dev/null && [ ! -e "$input" ]; then echo removed; exit 1; fi
           own="$(stat -L -c %d:%i "$input")"
           for descriptor in /proc/self/fd/*; do
               if [ "$(stat -L -c %d:%i "$descriptor" 2>/dev/null)" = "$own" ]; then
                   echo "a descriptor of the input: $descriptor"; exit 1
               fi
           done"#,
        &[],
    );
    let input = sandbox.input(&file, "own-video.mp4").unwrap();
    sandbox.arg(input);
    let ran = run(sandbox);
    assert!(
        ran.status.success(),
        "{}{}",
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&ran.stderr)
    );
    assert_eq!(
        std::fs::read(&source).unwrap(),
        b"the person's own bytes",
        "the input is unchanged"
    );
}

#[test]
fn inputs_keep_the_names_their_caller_gives_beside_each_other() {
    let host = private_directory();
    let mut sandbox = shell(r#"cat /input/archive.7z.001 /input/archive.7z.002"#, &[]);
    for (name, contents) in [("archive.7z.001", "first "), ("archive.7z.002", "second")] {
        seeddesk_atomic_file::write(host.path().join(name), contents.as_bytes()).unwrap();
        let file = File::open(host.path().join(name)).unwrap();
        sandbox.input(&file, name).unwrap();
    }
    let ran = run(sandbox);
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "first second");
    let file = File::open(host.path().join("archive.7z.001")).unwrap();
    for refused in ["", ".", "..", "nested/name", "/absolute"] {
        let error = ToolSandbox::new("/usr/bin/true")
            .input(&file, refused)
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput, "{refused:?}");
    }
    let mut twice = ToolSandbox::new("/usr/bin/true");
    twice.input(&file, "same").unwrap();
    twice.input(&file, "same").unwrap();
    assert_eq!(twice.command().unwrap_err().kind(), ErrorKind::InvalidInput);
}

/// The installation may reserve the user-namespace exception for the desktop
/// account; another user then starts bubblewrap directly.
#[test]
fn the_user_namespace_entry_is_used_only_where_this_user_may_run_it() {
    use std::os::unix::fs::PermissionsExt;
    let directory = private_directory();
    let entry = directory.path().join("seeddesk-userns-exec");
    seeddesk_atomic_file::write(&entry, b"#!/bin/sh\nexec \"$@\"\n").unwrap();
    for (mode, expected) in [(0o644, Path::new(BUBBLEWRAP)), (0o755, entry.as_path())] {
        std::fs::set_permissions(&entry, std::fs::Permissions::from_mode(mode)).unwrap();
        let command = launcher_through(&entry);
        assert_eq!(Path::new(command.get_program()), expected, "mode {mode:o}");
    }
    let absent = launcher_through(&directory.path().join("absent"));
    assert_eq!(Path::new(absent.get_program()), Path::new(BUBBLEWRAP));
}

#[test]
fn the_program_writes_nowhere_but_its_one_directory_and_private_scratch() {
    let output = private_directory();
    let marker = format!("seeddesk-tool-sandbox-{}", std::process::id());
    let mut sandbox = shell(
        r#"for name in /usr/kept /etc/kept /kept; do
               if (true > "$name") 2>/dev/null; then echo "wrote $name"; exit 1; fi
           done
           true > "/tmp/$1" && true > /output/kept"#,
        &[OsStr::new(&marker)],
    );
    sandbox.output_directory(output.path(), "/output");
    let ran = run(sandbox);
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stdout)
    );
    assert!(output.path().join("kept").is_file());
    assert!(!Path::new("/tmp").join(&marker).exists());
}

/// Private scratch lives in memory; bounding it stops a fill at the limit while without a bound the
/// same file fits. Nothing else in `/dev` takes a file, and devices still work.
#[test]
fn a_bounded_scratch_stops_a_program_filling_it_at_the_bound() {
    const BOUND: u64 = 64 * 1024;
    let fill = r#"for name in /tmp/fill /dev/shm/fill; do
                      if head -c "$1" /dev/zero > "$name" 2>/dev/null; then echo "filled $name"; exit 1; fi # atomic-write: exempt fills the bounded scratch on purpose; nothing reads it while it is written
                      [ "$(stat -c %s "$name")" -le "$2" ] || { echo "$name past the bound"; exit 1; }
                  done
                  if (true > /dev/kept) 2>/dev/null; then echo "wrote /dev/kept"; exit 1; fi
                  echo device > /dev/null"#;
    let past = (4 * BOUND).to_string();
    let bound = BOUND.to_string();
    let mut bounded = shell(fill, &[OsStr::new(&past), OsStr::new(&bound)]);
    bounded.scratch_limit(BOUND);
    let ran = run(bounded);
    assert!(
        ran.status.success(),
        "{}{}",
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&ran.stderr)
    );
    let ran = run(shell(
        r#"head -c "$1" /dev/zero > /tmp/fill && # atomic-write: exempt fills the unbounded scratch on purpose; read only after it is written
           [ "$(stat -c %s /tmp/fill)" -eq "$1" ]"#,
        &[OsStr::new(&past)],
    ));
    assert!(ran.status.success(), "an unbounded scratch takes the file");
}

#[test]
fn the_program_reaches_no_network_and_its_listener_sees_no_connection() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let ran = run({
        let mut sandbox = ToolSandbox::new("/usr/bin/bash");
        sandbox.args([
            "-c",
            "exec 3<>/dev/tcp/127.0.0.1/$1",
            "sandboxed",
            port.as_str(),
        ]);
        sandbox
    });
    assert!(
        !ran.status.success(),
        "the program reached the host network"
    );
    // A connect completes its handshake before it returns, so any connection
    // the program made is queued here by the time it has exited.
    let accepted = listener.accept();
    assert!(
        matches!(&accepted, Err(error) if error.kind() == ErrorKind::WouldBlock),
        "{accepted:?}"
    );
}

#[test]
fn the_kernel_wall_refuses_keys_io_uring_and_rare_sockets_across_repeated_spawns() {
    let script = r#"
import ctypes, errno, socket, sys

libc = ctypes.CDLL(None, use_errno=True)
syscall = libc.syscall
syscall.restype = ctypes.c_long

def call_errno(nr, *args):
    ctypes.set_errno(0)
    rc = syscall(ctypes.c_long(nr), *[ctypes.c_long(a) for a in args])
    return rc, ctypes.get_errno()

(
    sys_add_key,
    sys_request_key,
    sys_keyctl,
    sys_io_uring_setup,
    sys_io_uring_enter,
    sys_io_uring_register,
    sys_socket,
    sys_socketpair,
) = [int(value) for value in sys.argv[1:9]]

assert call_errno(sys_add_key, 0, 0, 0, 0, 0) == (-1, errno.EPERM), call_errno(sys_add_key, 0, 0, 0, 0, 0)
assert call_errno(sys_request_key, 0, 0, 0, 0) == (-1, errno.EPERM), call_errno(sys_request_key, 0, 0, 0, 0)
# KEYCTL_GET_KEYRING_ID = 0, KEY_SPEC_SESSION_KEYRING = -3.
assert call_errno(sys_keyctl, 0, -3, 0, 0, 0) == (-1, errno.EPERM), call_errno(sys_keyctl, 0, -3, 0, 0, 0)

assert call_errno(sys_io_uring_setup, 0, 0) == (-1, errno.ENOSYS), call_errno(sys_io_uring_setup, 0, 0)
assert call_errno(sys_io_uring_enter, -1, 0, 0, 0, 0, 0) == (-1, errno.ENOSYS), call_errno(sys_io_uring_enter, -1, 0, 0, 0, 0, 0)
assert call_errno(sys_io_uring_register, -1, 0, 0, 0) == (-1, errno.ENOSYS), call_errno(sys_io_uring_register, -1, 0, 0, 0)

assert call_errno(sys_socket, socket.AF_PACKET, socket.SOCK_RAW, 0) == (-1, errno.EAFNOSUPPORT)
fds = (ctypes.c_int * 2)(-1, -1)
assert call_errno(sys_socketpair, socket.AF_PACKET, socket.SOCK_RAW, 0, ctypes.addressof(fds)) == (-1, errno.EAFNOSUPPORT)

for family, kind in [
    (socket.AF_UNIX, socket.SOCK_STREAM),
    (socket.AF_INET, socket.SOCK_DGRAM),
    (socket.AF_INET6, socket.SOCK_DGRAM),
    (socket.AF_NETLINK, socket.SOCK_RAW),
]:
    sock = socket.socket(family, kind)
    sock.close()
left, right = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
left.close()
right.close()

assert call_errno(-1) == (-1, errno.ENOSYS)
print("KERNEL_WALL_OK")
"#;
    let mut sandbox = ToolSandbox::new("/usr/bin/python3");
    sandbox
        .args(["-I", "-c", script])
        .args(
            [
                libc::SYS_add_key,
                libc::SYS_request_key,
                libc::SYS_keyctl,
                libc::SYS_io_uring_setup,
                libc::SYS_io_uring_enter,
                libc::SYS_io_uring_register,
                libc::SYS_socket,
                libc::SYS_socketpair,
            ]
            .map(|nr| nr.to_string()),
        )
        .limit(Resource::FileSize, 0);
    let mut command = sandbox.command().unwrap();
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for attempt in 0..2 {
        let ran = command.output().unwrap();
        assert!(
            ran.status.success(),
            "attempt {attempt}: stdout={} stderr={}",
            String::from_utf8_lossy(&ran.stdout),
            String::from_utf8_lossy(&ran.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&ran.stdout), "KERNEL_WALL_OK\n");
    }
    drop(command);

    // A missing placed kernel-wall descriptor fails closed: bubblewrap refuses
    // to start and the program never runs.
    let mut missing_wall = shell("echo started", &[]);
    missing_wall.placed_kernel_wall(i32::MAX);
    let ran = run(missing_wall);
    assert!(
        !ran.status.success(),
        "bubblewrap started without a kernel wall"
    );
    assert!(ran.stdout.is_empty(), "the program ran without a wall");
}

#[test]
fn an_ordinary_tool_sandbox_keeps_nested_user_namespaces() {
    let mut sandbox = ToolSandbox::new("/usr/bin/unshare");
    sandbox.args(["--user", "/usr/bin/true"]);
    let ran = run(sandbox);
    assert!(
        ran.status.success(),
        "nested user namespace failed: stdout={} stderr={}",
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&ran.stderr)
    );
}

#[test]
fn mounts_before_remount_sit_after_other_mounts_and_directly_before_remount_ro_root() {
    let host = private_directory();
    let output = private_directory();
    seeddesk_atomic_file::write(host.path().join("input.txt"), b"data").unwrap();
    let input = File::open(host.path().join("input.txt")).unwrap();
    let mut sandbox = ToolSandbox::new("/usr/bin/true");
    sandbox.input(&input, "input.txt").unwrap();
    sandbox
        .output_directory(output.path(), "/output")
        .mounts_before_remount(["--ro-bind", "/extra/src", "/extra/dst"]);
    let command = sandbox.command().unwrap();
    let args: Vec<&OsStr> = command.get_args().collect();
    let remount = args
        .windows(2)
        .position(|pair| pair == [OsStr::new("--remount-ro"), OsStr::new("/")])
        .expect("missing --remount-ro /");
    let extra = args
        .windows(3)
        .position(|window| {
            window
                == [
                    OsStr::new("--ro-bind"),
                    OsStr::new("/extra/src"),
                    OsStr::new("/extra/dst"),
                ]
        })
        .expect("missing extra mount");
    assert_eq!(extra + 3, remount, "args={args:?}");
    let output_bind = args
        .windows(3)
        .position(|window| {
            window
                == [
                    OsStr::new("--bind"),
                    output.path().as_os_str(),
                    OsStr::new("/output"),
                ]
        })
        .expect("missing output bind");
    assert!(output_bind + 3 <= extra, "args={args:?}");
}

#[test]
fn the_program_starts_with_only_the_environment_its_caller_gives() {
    let mut sandbox = ToolSandbox::new("/usr/bin/env");
    sandbox.env("LANG", "C");
    let mut command = sandbox.command().unwrap();
    // Even a variable set on the command never reaches the program.
    let ran = command
        .env("SEEDDESK_TOOL_SANDBOX_LEAK", "leaked")
        .stdout(Stdio::piped())
        .output()
        .unwrap();
    assert!(ran.status.success());
    // Bubblewrap itself names the directory the program starts in.
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "LANG=C\nPWD=/\n");
}

fn limit_line(limits: &str, name: &str) -> String {
    limits
        .lines()
        .find(|line| line.starts_with(name))
        .unwrap_or_else(|| panic!("no {name} in {limits}"))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn limits_are_only_those_the_caller_chose() {
    let mut limited = ToolSandbox::new("/usr/bin/cat");
    limited
        .arg("/proc/self/limits")
        .limit(Resource::FileSize, 32 * 1024 * 1024)
        .limit(Resource::CoreDump, 0);
    let limited = String::from_utf8(run(limited).stdout).unwrap();
    assert_eq!(
        limit_line(&limited, "Max file size"),
        "Max file size 33554432 33554432 bytes"
    );
    assert_eq!(
        limit_line(&limited, "Max core file size"),
        "Max core file size 0 0 bytes"
    );
    let mut unlimited = ToolSandbox::new("/usr/bin/cat");
    unlimited.arg("/proc/self/limits");
    let unlimited = String::from_utf8(run(unlimited).stdout).unwrap();
    let own = std::fs::read_to_string("/proc/self/limits").unwrap();
    for name in ["Max file size", "Max address space", "Max cpu time"] {
        assert_eq!(limit_line(&unlimited, name), limit_line(&own, name));
    }
}

#[test]
fn a_held_writable_directory_is_the_one_its_caller_opened_whatever_its_name_becomes() {
    let host = private_directory();
    let made = host.path().join("workspace");
    std::fs::create_dir(&made).unwrap();
    let held = opened_directory(&made);
    let elsewhere = host.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let mut sandbox = shell(r#"true > /output/kept"#, &[]);
    sandbox.held_output_directory(&held, "/output").unwrap();
    let mut command = sandbox.command().unwrap();
    let arguments: Vec<_> = command.get_args().collect();
    assert!(
        !arguments
            .iter()
            .any(|argument| *argument == made.as_os_str()),
        "the directory's name is not handed over"
    );
    let moved = host.path().join("moved");
    std::fs::rename(&made, &moved).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &made).unwrap();
    let ran = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    drop(command);
    assert!(
        ran.status.success(),
        "{}{}",
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&ran.stderr)
    );
    assert!(moved.join("kept").is_file());
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);

    let file = host.path().join("file");
    seeddesk_atomic_file::write(&file, b"").unwrap();
    let error = ToolSandbox::new("/usr/bin/true")
        .held_output_directory(&File::open(&file).unwrap(), "/output")
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidInput, "{error}");
    for inside in ["/usr", "/tmp", "/input", "relative", "/output/nested", "/"] {
        let mut sandbox = ToolSandbox::new("/usr/bin/true");
        sandbox.held_output_directory(&held, inside).unwrap();
        let error = sandbox.command().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput, "{inside}: {error}");
    }
    let mut twice = ToolSandbox::new("/usr/bin/true");
    twice
        .held_output_directory(&held, "/output")
        .unwrap()
        .output_directory(moved, "/other");
    assert_eq!(twice.command().unwrap_err().kind(), ErrorKind::InvalidInput);
}

#[test]
fn an_unusable_writable_directory_or_missing_program_is_refused() {
    let output = private_directory();
    for inside in ["/usr", "/tmp", "/input", "relative", "/output/nested", "/"] {
        let mut sandbox = ToolSandbox::new("/usr/bin/true");
        sandbox.output_directory(output.path(), inside);
        let error = sandbox.command().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput, "{inside}: {error}");
    }
    let link = output.path().join("link");
    std::os::unix::fs::symlink(output.path(), &link).unwrap();
    let mut linked = ToolSandbox::new("/usr/bin/true");
    linked.output_directory(&link, "/output");
    assert_eq!(
        linked.command().unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    let mut twice = ToolSandbox::new("/usr/bin/true");
    twice
        .output_directory(output.path(), "/output")
        .output_directory(output.path(), "/other");
    assert_eq!(twice.command().unwrap_err().kind(), ErrorKind::InvalidInput);
    let missing = ToolSandbox::new("/usr/bin/seeddesk-tool-sandbox-absent")
        .command()
        .unwrap_err();
    assert_eq!(missing.kind(), ErrorKind::NotFound);
    assert!(
        missing.to_string().contains("is not installed"),
        "{missing}"
    );
}

#[test]
fn a_failing_program_still_finds_that_the_sandbox_itself_starts() {
    sandbox_starts().unwrap();
    assert!(!run(ToolSandbox::new("/usr/bin/false")).status.success());
}

#[test]
fn the_start_probe_reads_a_named_input_through_the_real_read_only_bind() {
    use std::os::unix::fs::MetadataExt;
    let mut path = None;
    sandbox_probe(&seeddesk_wait::Forever, |sandbox| {
        assert_eq!(sandbox.inputs.len(), 1);
        assert_eq!(sandbox.inputs[0].2, "probe");
        let file = &sandbox.handed_over[0];
        assert_eq!(rustix::fs::fstat(file)?.st_nlink, 1);
        assert_eq!(
            rustix::fs::fcntl_getfl(file)? & rustix::fs::OFlags::ACCMODE,
            rustix::fs::OFlags::RDONLY
        );
        // descriptor-path: in-process inspect the descriptor this probe owns
        let host = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
        assert_eq!(std::fs::metadata(&host)?.nlink(), 1);
        assert_eq!(std::fs::read(&host)?, b"SeedDesk sandbox input\n");
        path = Some(host);
        sandbox.command()
    })
    .unwrap();
    assert!(!path.unwrap().exists(), "the probe removes its named input");
}

fn probe_fixture(script: &str, bound: &impl seeddesk_wait::Bound) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let directory = private_directory();
    let entry = directory.path().join("bwrap-fixture");
    seeddesk_atomic_file::write(&entry, format!("#!/bin/sh\n{script}\n").as_bytes()).unwrap();
    std::fs::set_permissions(&entry, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut input_path = None;
    let result = sandbox_probe(bound, |sandbox| {
        // descriptor-path: in-process inspect this fixture's own probe input
        input_path = Some(std::fs::read_link(format!(
            "/proc/self/fd/{}",
            sandbox.handed_over[0].as_raw_fd()
        ))?);
        sandbox.command_with_launcher(Command::new(&entry))
    });
    assert!(
        !input_path.unwrap().exists(),
        "a failed probe removes its input"
    );
    result
}

#[test]
fn the_start_probe_rejects_a_payload_that_cannot_verify_its_input() {
    let error = sandbox_probe(&seeddesk_wait::Forever, |sandbox| {
        // descriptor-path: in-process alter only the input this test owns
        let host = std::fs::read_link(format!(
            "/proc/self/fd/{}",
            sandbox.handed_over[0].as_raw_fd()
        ))?;
        let writer = rustix::fs::open(
            host,
            rustix::fs::OFlags::WRONLY | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )?;
        rustix::io::write(writer, b"wrong")?;
        sandbox.command()
    })
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("the sandbox could not read its test input"),
        "{error}"
    );
}

#[test]
fn the_start_probe_reports_an_old_bubblewraps_missing_input_option() {
    let error = probe_fixture(
        r#"for option; do
               if [ "$option" = --ro-bind-fd ]; then
                   echo 'bwrap: Unknown option --ro-bind-fd' >&2; exit 1
               fi
           done
           exit 0"#,
        &seeddesk_wait::Forever,
    )
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "the sandbox could not start: bwrap: Unknown option --ro-bind-fd"
    );
}

#[test]
fn the_start_probe_keeps_failure_reasons_and_bounds_its_output() {
    let error = probe_fixture("exit 7", &seeddesk_wait::Forever).unwrap_err();
    assert!(error.to_string().contains("exit status: 7"), "{error}");
    let error = probe_fixture("head -c 4097 /dev/zero >&2", &seeddesk_wait::Forever).unwrap_err();
    assert_eq!(error.to_string(), "the sandbox could not start");
}

#[test]
fn the_start_probe_uses_its_callers_lapsed_bound() {
    let error = probe_fixture("exec /usr/bin/sleep infinity", &seeddesk_wait::Now).unwrap_err();
    assert_eq!(error.to_string(), "the sandbox did not start in time");
}

#[test]
fn the_user_namespace_entry_is_the_one_the_installation_publishes() {
    let locations = include_str!("../../../src/locations.conf");
    let published = locations
        .lines()
        .find_map(|line| line.strip_prefix("USER_NAMESPACE_EXEC="))
        .unwrap();
    assert_eq!(published, USER_NAMESPACE_EXEC);
}

fn opened_directory(path: &Path) -> OwnedFd {
    use rustix::fs::{open, Mode, OFlags};
    open(
        path,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .unwrap()
}

#[test]
fn a_read_only_directory_is_seen_where_its_caller_places_it_and_stays_unchanged() {
    let host = private_directory();
    seeddesk_atomic_file::write(host.path().join("entry"), b"definitions").unwrap();
    let directory = opened_directory(host.path());
    let mut sandbox = shell(
        r#"[ "$(cat /data/home/mime/entry)" = definitions ] || { echo unreadable; exit 1; }
           for name in /data/home/mime/new /data/home/new /data/new; do
               if (true > "$name") 2>/dev/null; then echo "wrote $name"; exit 1; fi
           done
           if rm -f /data/home/mime/entry 2>/dev/null && [ ! -e /data/home/mime/entry ]; then
               echo removed; exit 1
           fi"#,
        &[],
    );
    sandbox
        .read_only_directory(&directory, "/data/home/mime")
        .unwrap();
    let ran = run(sandbox);
    assert!(
        ran.status.success(),
        "{}{}",
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&ran.stderr)
    );
    assert_eq!(
        std::fs::read_dir(host.path()).unwrap().count(),
        1,
        "nothing was added to the directory"
    );
}

#[test]
fn a_read_only_data_file_reads_as_its_bytes_and_cannot_be_written() {
    let host = private_directory();
    let config = host.path().join("config");
    seeddesk_atomic_file::write(&config, b"the directory's own").unwrap();
    let directory = opened_directory(host.path());
    let mut sandbox = shell(
        r#"[ "$(cat /data/repo/config)" = 'given "bytes"' ] || { echo "read: $(cat /data/repo/config)"; exit 1; }
           if (true > /data/repo/config) 2>/dev/null; then echo truncated; exit 1; fi
           if (true >> /data/repo/config) 2>/dev/null; then echo appended; exit 1; fi
           if rm -f /data/repo/config 2>/dev/null && [ ! -e /data/repo/config ]; then
               echo removed; exit 1
           fi"#,
        &[],
    );
    sandbox
        .read_only_directory(&directory, "/data/repo")
        .unwrap()
        .read_only_data(b"given \"bytes\"", "/data/repo/config")
        .unwrap();
    let ran = run(sandbox);
    assert!(
        ran.status.success(),
        "{}{}",
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&ran.stderr)
    );
    assert_eq!(std::fs::read(&config).unwrap(), b"the directory's own");
}

#[test]
fn a_read_only_data_file_lies_only_on_a_file_inside_a_read_only_directory() {
    let host = private_directory();
    let directory = opened_directory(host.path());
    let output = private_directory();
    let refused: [&[&str]; 7] = [
        &["/data/repo"],
        &["/elsewhere/config"],
        &["/usr/share/config"],
        &["/output/config"],
        &["relative/config"],
        &["/data/repo/../config"],
        &["/data/repo/config", "/data/repo/config"],
    ];
    for places in refused {
        let mut sandbox = ToolSandbox::new("/usr/bin/true");
        sandbox
            .output_directory(output.path(), "/output")
            .read_only_directory(&directory, "/data/repo")
            .unwrap();
        for place in places {
            sandbox.read_only_data(b"bytes", place).unwrap();
        }
        let error = sandbox.command().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput, "{places:?}: {error}");
    }

    let mut missing = shell("echo started", &[]);
    missing
        .read_only_directory(&directory, "/data/repo")
        .unwrap()
        .read_only_data(b"bytes", "/data/repo/absent")
        .unwrap();
    let ran = run(missing);
    assert!(!ran.status.success());
    assert!(!String::from_utf8_lossy(&ran.stdout).contains("started"));
    assert!(!host.path().join("absent").exists());
}

#[test]
fn a_read_only_directory_takes_only_a_new_place_of_its_own() {
    let host = private_directory();
    let directory = opened_directory(host.path());
    let output = private_directory();
    let refused: [&[&str]; 10] = [
        &["/usr/share/mime"],
        &["/input/mime"],
        &["/tmp"],
        &["relative/mime"],
        &["/"],
        &["/data/../usr"],
        &["/output/mime"],
        &["/data/home", "/data/home/mime"],
        &["/data/home/mime", "/data/home"],
        &["/data/one", "/data/one"],
    ];
    for places in refused {
        let mut sandbox = ToolSandbox::new("/usr/bin/true");
        sandbox.output_directory(output.path(), "/output");
        for place in places {
            sandbox.read_only_directory(&directory, place).unwrap();
        }
        let error = sandbox.command().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput, "{places:?}: {error}");
    }
    let mut beside = ToolSandbox::new("/usr/bin/true");
    beside
        .read_only_directory(&directory, "/data/home/mime")
        .unwrap()
        .read_only_directory(&directory, "/data/0/mime")
        .unwrap();
    beside.command().unwrap();
    let file = host.path().join("file");
    seeddesk_atomic_file::write(&file, b"").unwrap();
    let error = ToolSandbox::new("/usr/bin/true")
        .read_only_directory(&File::open(&file).unwrap(), "/data/mime")
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidInput, "{error}");
}

fn assert_refused_unstarted(ran: &Output) {
    let errors = String::from_utf8_lossy(&ran.stderr);
    assert!(!ran.status.success(), "the program started: {errors}");
    // A bubblewrap that compares what it mounted refuses before the check.
    assert!(
        (changed(ran.status) && errors.lines().any(|line| line == CHANGED))
            || errors.contains("bwrap:"),
        "{}: {errors}",
        ran.status
    );
    assert!(ran.stdout.is_empty(), "the program spoke");
}

/// The kernel names a removed directory by its old path with " (deleted)"
/// added. A link of that name leads bubblewrap elsewhere, and the program
/// does not start on it, whichever way the directory was handed over.
#[test]
fn a_name_that_leads_elsewhere_than_the_held_object_starts_nothing() {
    let host = private_directory();
    let elsewhere = host.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let planted = |name: &str| {
        let made = host.path().join(name);
        std::fs::create_dir(&made).unwrap();
        let held = opened_directory(&made);
        std::fs::remove_dir(&made).unwrap();
        std::os::unix::fs::symlink(&elsewhere, host.path().join(format!("{name} (deleted)")))
            .unwrap();
        held
    };
    let writable = planted("writable");
    let mut sandbox = shell("echo started; true > /output/kept", &[]);
    sandbox.held_output_directory(&writable, "/output").unwrap();
    assert_refused_unstarted(&run(sandbox));
    assert_eq!(
        std::fs::read_dir(&elsewhere).unwrap().count(),
        0,
        "the link's target took nothing"
    );

    let directory = planted("directory");
    let mut sandbox = shell("echo started", &[]);
    sandbox
        .read_only_directory(&directory, "/data/mime")
        .unwrap();
    assert_refused_unstarted(&run(sandbox));

    let input = planted("input");
    let mut sandbox = shell("echo started", &[]);
    sandbox.input(&input, "input").unwrap();
    assert_refused_unstarted(&run(sandbox));
}

#[test]
fn one_differing_place_among_several_is_refused_with_the_marker() {
    let host = private_directory();
    let output = private_directory();
    seeddesk_atomic_file::write(host.path().join("file"), b"contents").unwrap();
    let file = File::open(host.path().join("file")).unwrap();
    let directory = opened_directory(host.path());
    let given = |tamper: &dyn Fn(&mut ToolSandbox)| {
        let mut sandbox = shell("echo started", &[]);
        sandbox.input(&file, "first").unwrap();
        sandbox.input(&file, "second").unwrap();
        sandbox
            .read_only_directory(&directory, "/data/mime")
            .unwrap()
            .held_output_directory(&opened_directory(output.path()), "/output")
            .unwrap();
        tamper(&mut sandbox);
        run(sandbox)
    };
    let ran = given(&|_| {});
    assert!(
        ran.status.success() && ran.stdout == b"started\n",
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    let other = |identity: &mut Identity| identity.inode = identity.inode.wrapping_add(1);
    let tampers: [&dyn Fn(&mut ToolSandbox); 5] = [
        &|sandbox| other(&mut sandbox.inputs[0].1),
        &|sandbox| other(&mut sandbox.inputs[1].1),
        &|sandbox| sandbox.inputs[1].1.device = sandbox.inputs[1].1.device.wrapping_add(1),
        &|sandbox| other(&mut sandbox.directories[0].1),
        &|sandbox| match &mut sandbox.writable[0].0 {
            Writable::Held(_, identity) => other(identity),
            Writable::Named(_) => unreachable!("the directory is held"),
        },
    ];
    for (index, tamper) in tampers.into_iter().enumerate() {
        let ran = given(tamper);
        assert!(changed(ran.status), "{index}: {}", ran.status);
        assert_eq!(
            String::from_utf8_lossy(&ran.stderr),
            format!("{CHANGED}\n"),
            "{index}"
        );
        assert!(ran.stdout.is_empty(), "{index}");
    }
}

#[test]
fn the_check_passes_the_program_everything_it_was_given() {
    use std::io::Write;
    let host = private_directory();
    let names = [
        "plain",
        "two words",
        "-n",
        "$(echo started)",
        "`echo started`",
        "quote\"'\\",
        "line\nbreak",
        "*",
    ];
    let mut sandbox = shell(
        r#"[ "$#" = 4 ] && [ -z "$1" ] && [ "$2" = 'a "b" $c' ] && [ "$3" = "
" ] && [ "$4" = /input/plain ] || { echo "arguments: $*"; exit 1; }
           [ "$(cat /input/*)" = "$(printf '%s' "$EXPECTED")" ] || { echo inputs; exit 1; }
           read -r said && [ "$said" = words ] || { echo "input: $said"; exit 1; }
           [ -z "$check_count$check_found" ] || { echo "leaked"; exit 1; }
           exit 9"#,
        &[],
    );
    let mut files = Vec::new();
    let mut sorted = names;
    sorted.sort_unstable();
    for name in names {
        seeddesk_atomic_file::write(host.path().join(name), format!("<{name}>").as_bytes())
            .unwrap();
        files.push(File::open(host.path().join(name)).unwrap());
    }
    for (file, name) in files.iter().zip(names) {
        sandbox.input(file, name).unwrap();
    }
    let expected: String = sorted.iter().map(|name| format!("<{name}>")).collect();
    sandbox
        .args(["", "a \"b\" $c", "\n", "/input/plain"])
        .env("LC_ALL", "C")
        .env("EXPECTED", expected);
    let mut command = sandbox.command().unwrap();
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(command);
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"words\nmore\n")
        .unwrap();
    let ran = child.wait_with_output().unwrap();
    assert_eq!(
        ran.status.code(),
        Some(9),
        "{}{}",
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&ran.stderr)
    );
}

#[test]
fn the_check_says_the_marker_its_callers_look_for() {
    assert!(CHECK.contains(&format!("'{CHANGED}' >&2\nexit {CHANGED_STATUS}")));
}
