//! Real libpam and the helper transaction, in a private test machine.
//!
//! The outer seal preserves its account. Bubblewrap maps that one account to
//! namespace root, then exposes only the test executable, its library closure,
//! synthetic NSS and the test's PAM policy/module. No host PAM policy, shadow,
//! home, service socket or writable directory enters this second namespace.
//! Its single UID mapping cannot make a root-to-session-user transition: only
//! that step is injected. The installed-helper VM case owns that transition.
use super::helper::{helper_main_using, Message, HELPER_ARGUMENT, WIRE_LIMIT};
use crate::desktop_protocol::{
    AuthenticationOutcome as Outcome, CredentialFault as Fault, SessionPromptStyle as Style,
    SessionResponse,
};
use seeddesk_test_seal::hang_guard;
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
        unix::{
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const ENTRY: &str = "authentication::native::helper_entry";
const WIRE_ENTRY: &str = "authentication::native::wire_retirement_entry";
// These are external stall guards. No assertion about product time uses them.
const STALL_GUARD: Duration = Duration::from_secs(180);

const MODULE_DIRECTORIES: &[&str] = &[
    "/usr/lib/x86_64-linux-gnu/security",
    "/usr/lib/security",
    "/usr/lib64/security",
    "/usr/lib/aarch64-linux-gnu/security",
];
const TEST_MODULES: &[&str] = &["pam_permit.so", "pam_deny.so"];

fn module_directory_at(
    root: &Path,
    mut verify: impl FnMut(&Path) -> anyhow::Result<()>,
) -> anyhow::Result<PathBuf> {
    crate::system_executables::first_verified_path(MODULE_DIRECTORIES, |candidate| {
        let directory = root.join(candidate.strip_prefix("/")?);
        let mut complete = true;
        for module in TEST_MODULES {
            let path = directory.join(module);
            match fs::symlink_metadata(&path) {
                Ok(_) => verify(&path)?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => complete = false,
                Err(error) => return Err(error.into()),
            }
        }
        Ok(complete.then_some(directory))
    })
}

#[test]
fn pam_module_discovery_uses_ordered_complete_fixture_directories() {
    let root = tempfile::tempdir().unwrap();
    let paths: Vec<_> = MODULE_DIRECTORIES
        .iter()
        .map(|path| root.path().join(path.trim_start_matches('/')))
        .collect();
    let verify = |path: &Path| -> anyhow::Result<()> {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::symlink_metadata(path)?;
        anyhow::ensure!(
            metadata.is_file() && metadata.mode() & 0o022 == 0,
            "unsafe module"
        );
        Ok(())
    };
    assert!(module_directory_at(root.path(), verify).is_err());
    for directory in paths.iter().rev() {
        fs::create_dir_all(directory).unwrap();
        for module in TEST_MODULES {
            let path = directory.join(module);
            seeddesk_atomic_file::write(&path, b"fixture module").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        assert_eq!(
            module_directory_at(root.path(), verify).unwrap(),
            *directory
        );
    }
    fs::remove_file(paths[0].join(TEST_MODULES[1])).unwrap();
    assert_eq!(module_directory_at(root.path(), verify).unwrap(), paths[1]);
    // A present unsafe module must refuse, including in an incomplete first
    // directory; a later safe directory cannot conceal it.
    fs::set_permissions(
        paths[0].join(TEST_MODULES[0]),
        fs::Permissions::from_mode(0o666),
    )
    .unwrap();
    assert!(module_directory_at(root.path(), verify).is_err());
    fs::remove_file(paths[0].join(TEST_MODULES[0])).unwrap();
    std::os::unix::fs::symlink(
        paths[1].join(TEST_MODULES[0]),
        paths[0].join(TEST_MODULES[0]),
    )
    .unwrap();
    assert!(module_directory_at(root.path(), verify).is_err());
}

enum FixtureProcess {
    Owned(seeddesk_test_seal::process::OwnedProcess),
    Direct(Option<Child>),
}

impl FixtureProcess {
    fn spawn(
        command: &mut Command,
        directory: &Path,
        output: &Path,
        errors: &Path,
        direct: bool,
    ) -> Self {
        if direct {
            // The real supervisor requires the actual child's exit status and
            // owns kill/wait. The PID namespace contains detached descendants.
            #[allow(clippy::disallowed_methods)]
            // atomic-write: exempt captures a child's output, read after it exits
            command
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(fs::File::create(output).unwrap())
                .stderr(fs::File::create(errors).unwrap());
            return Self::Direct(Some(
                command.spawn().expect("start supervised PAM namespace"),
            ));
        }
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt captures a child's output, read after it exits
        let mut spec =
            seeddesk_test_seal::process::ProcessSpec::new(command.get_program(), directory)
                .env("PATH", "/usr/bin:/bin")
                .env("LANG", "C.UTF-8")
                .stdout(fs::File::create(output).unwrap().into())
                .stderr(fs::File::create(errors).unwrap().into());
        for argument in command.get_args() {
            spec = spec.arg(argument);
        }
        let mut owner = seeddesk_test_seal::process::OwnedProcess::spawn_held(spec).unwrap();
        owner.release().unwrap();
        Self::Owned(owner)
    }

    /// Readable once the process may have ended: its custodian's report, or
    /// its pidfd, on a descriptor of its own.
    fn ending(&self) -> std::os::fd::OwnedFd {
        use std::os::fd::AsFd;
        match self {
            Self::Owned(owner) => owner.reports().try_clone_to_owned(),
            Self::Direct(child) => seeddesk_wait::Process::of_child(child.as_ref().unwrap())
                .and_then(|process| process.as_fd().try_clone_to_owned()),
        }
        .expect("watch the PAM fixture process for its end")
    }

    fn exited(&mut self) -> bool {
        match self {
            Self::Owned(owner) => {
                let state = owner.snapshot().unwrap();
                state.exit_code.is_some() || state.complete
            }
            Self::Direct(child) => {
                let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
                assert_eq!(
                    unsafe {
                        libc::waitid(
                            libc::P_PID,
                            child.as_ref().unwrap().id(),
                            info.as_mut_ptr(),
                            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                        )
                    },
                    0
                );
                unsafe { info.assume_init().si_pid() != 0 }
            }
        }
    }

    fn take_child(&mut self) -> Child {
        match self {
            Self::Direct(child) => child.take().unwrap(),
            _ => panic!("only the real helper child may be supervised"),
        }
    }

    fn finish(&mut self) -> i32 {
        match self {
            Self::Owned(owner) => {
                let state = owner.finish().expect("retire every PAM fixture descendant");
                assert!(state.complete && !state.cancelled);
                state.exit_code.expect("PAM fixture exited without status")
            }
            Self::Direct(_) => panic!("the production supervisor owns this helper's retirement"),
        }
    }
}

impl Drop for FixtureProcess {
    fn drop(&mut self) {
        if let Self::Direct(Some(child)) = self {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// A fresh test-owned PAM machine; it cannot open the host's authentication
/// files. Each attempt gets a new root and namespaces, even within one fixture.
struct PamFixture {
    directory: tempfile::TempDir,
    executable: PathBuf,
    libraries: BTreeSet<PathBuf>,
    module_directory: PathBuf,
    clock: &'static crate::clock::harness::HarnessClock,
}

struct AttemptConfig<'a> {
    policy: Option<&'a str>,
    service_path: &'a str,
    extra_policies: Vec<(&'a str, &'a str)>,
    uid: u32,
    user: &'a str,
    namespace_uid: u32,
    service_mode: u32,
    directory_mode: u32,
    symlink: bool,
    supervised: bool,
}

impl<'a> AttemptConfig<'a> {
    fn policy(policy: &'a str) -> Self {
        Self {
            policy: Some(policy),
            service_path: super::PAM_SERVICE_PATH,
            extra_policies: Vec::new(),
            uid: 1001,
            user: "seedtest",
            namespace_uid: 0,
            service_mode: 0o644,
            directory_mode: 0o755,
            symlink: false,
            supervised: false,
        }
    }
}

impl PamFixture {
    fn new() -> Self {
        seeddesk_test_seal::assert_sealed("the native PAM fixture");
        let directory = tempfile::tempdir().unwrap();
        let clock_directory = directory.path().join("clock");
        fs::create_dir(&clock_directory).unwrap();
        let clock = crate::clock::harness::HarnessClock::install(&clock_directory);
        let module = directory.path().join("module.so");
        let source =
            Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../..")).join("tests/vm/pam_fixture.c");
        let mut compiler = Command::new("/usr/bin/gcc");
        compiler
            .args([
                "-shared",
                "-fPIC",
                "-O2",
                "-Wall",
                "-Wextra",
                "-Werror",
                "-DSEEDDESK_PAM_NATIVE",
            ])
            .arg(source)
            .arg("-o")
            .arg(&module);
        Self::run_tool(&mut compiler, directory.path(), "compiler");
        let executable = std::env::current_exe().unwrap();
        let mut libraries = BTreeSet::new();
        for (index, program) in [&executable, &module].into_iter().enumerate() {
            let output = Self::run_tool(
                Command::new("/usr/bin/ldd").arg(program),
                directory.path(),
                &format!("libraries-{index}"),
            );
            for line in output.lines() {
                assert!(
                    !line.contains("not found"),
                    "PAM fixture library closure is incomplete"
                );
                for word in line.split_whitespace().filter(|word| word.starts_with('/')) {
                    let path = PathBuf::from(word);
                    assert!(path.is_file(), "PAM fixture library is not a file");
                    libraries.insert(path);
                }
            }
        }
        assert!(
            libraries
                .iter()
                .any(|path| path.file_name().is_some_and(|name| name == "libpam.so.0")),
            "the native fixture must link real libpam"
        );
        Self {
            directory,
            executable,
            libraries,
            module_directory: module_directory_at(Path::new("/"), |path| {
                crate::system_executables::verify_stable_system_regular_file(
                    path,
                    "native PAM test module",
                )
            })
            .expect("find trusted pam_permit and pam_deny modules"),
            clock,
        }
    }

    fn run_tool(command: &mut Command, directory: &Path, label: &str) -> String {
        let output = directory.join(format!("{label}.out"));
        let errors = directory.join(format!("{label}.err"));
        let mut process = FixtureProcess::spawn(command, directory, &output, &errors, false);
        assert_eq!(
            process.finish(),
            0,
            "PAM fixture build/tool failed at {label}"
        );
        fs::read_to_string(output).unwrap()
    }

    fn start(&self, policy: &str, uid: u32, user: &str, namespace_uid: u32) -> PamAttempt {
        let mut config = AttemptConfig::policy(policy);
        config.uid = uid;
        config.user = user;
        config.namespace_uid = namespace_uid;
        self.start_configured(config)
    }

    fn start_configured(&self, config: AttemptConfig<'_>) -> PamAttempt {
        let AttemptConfig {
            policy,
            service_path,
            extra_policies,
            uid,
            user,
            namespace_uid,
            service_mode,
            directory_mode,
            symlink,
            supervised,
        } = config;
        let state = tempfile::tempdir_in(self.directory.path()).unwrap();
        seeddesk_atomic_file::write(
            state.path().join("passwd"),
            "root:x:0:0::/root:/missing\nseedtest:x:1001:1001::/home/seedtest:/missing\n",
        )
        .unwrap();
        seeddesk_atomic_file::write(state.path().join("group"), "root:x:0:\nseedtest:x:1001:\n")
            .unwrap();
        seeddesk_atomic_file::write(
            state.path().join("nsswitch.conf"),
            "passwd: files\ngroup: files\nshadow: files\n",
        )
        .unwrap();
        seeddesk_atomic_file::write(state.path().join("service"), policy.unwrap_or("")).unwrap();
        fs::set_permissions(
            state.path().join("service"),
            fs::Permissions::from_mode(service_mode),
        )
        .unwrap();
        let listener = UnixListener::bind(state.path().join("control")).unwrap();
        listener.set_nonblocking(true).unwrap();
        let wire_listener = UnixListener::bind(state.path().join("wire")).unwrap();
        wire_listener.set_nonblocking(true).unwrap();
        let descendants = UnixListener::bind(state.path().join("descendant")).unwrap();
        descendants.set_nonblocking(true).unwrap();
        let mut command = Command::new("/usr/bin/bwrap");
        command.args([
            "--unshare-all",
            "--uid",
            &namespace_uid.to_string(),
            "--gid",
            &namespace_uid.to_string(),
            "--die-with-parent",
            "--cap-drop",
            "ALL",
            "--clearenv",
            "--setenv",
            "LANG",
            "C.UTF-8",
            "--setenv",
            "PAM_FIXTURE_UID",
            &uid.to_string(),
            "--setenv",
            "PAM_FIXTURE_USER",
            user,
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
            "--dir",
            "/etc/pam.d",
            "--dir",
            "/usr/lib/pam.d",
            "--dir",
            crate::locations::PRIVATE_PAM_DIRECTORY,
            "--dir",
            "/run",
            "--dir",
            "/home",
            "--chdir",
            "/",
        ]);
        command
            .arg("--ro-bind")
            .arg(&self.executable)
            .arg("/helper");
        // Only the clock and its selected watchdog names cross the boundary.
        // Choose opt-ins before starting an attempt; neither file is writable
        // from the helper. No surrounding session directory is exposed.
        command
            .arg("--ro-bind")
            .arg(self.clock.path())
            .arg("/clock/harness.clock")
            .args([
                "--setenv",
                crate::clock::HARNESS_CLOCK_VARIABLE,
                "/clock/harness.clock",
            ]);
        let opted_in = self.clock.path().with_extension("watchdogs");
        if opted_in.is_file() {
            command
                .arg("--ro-bind")
                .arg(opted_in)
                .arg("/clock/harness.watchdogs");
        }
        for path in &self.libraries {
            command.arg("--ro-bind").arg(path).arg(path);
        }
        for namespace in ["user", "mnt", "pid", "net", "ipc"] {
            use std::os::unix::fs::MetadataExt;
            let inode = fs::metadata(format!("/proc/self/ns/{namespace}"))
                .unwrap()
                .ino();
            command.args([
                "--setenv",
                &format!("PAM_FIXTURE_OUTER_{namespace}"),
                &inode.to_string(),
            ]);
        }
        let marker = state.path().join("outside");
        seeddesk_atomic_file::write(&marker, b"outside").unwrap();
        command
            .args(["--setenv", "PAM_FIXTURE_OUTER_MARKER"])
            .arg(&marker);
        for name in ["passwd", "group", "nsswitch.conf"] {
            command
                .arg("--ro-bind")
                .arg(state.path().join(name))
                .arg(format!("/etc/{name}"));
        }
        if policy.is_some() {
            command
                .arg("--ro-bind")
                .arg(state.path().join("service"))
                .arg(if symlink {
                    "/service-target"
                } else {
                    service_path
                });
            if symlink {
                command.args(["--symlink", "/service-target", service_path]);
            }
        }
        command.args([
            "--chmod",
            &format!("{directory_mode:o}"),
            Path::new(service_path).parent().unwrap().to_str().unwrap(),
        ]);
        for (index, (path, policy)) in extra_policies.iter().enumerate() {
            let file = state.path().join(format!("extra-policy-{index}"));
            seeddesk_atomic_file::write(&file, policy).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
            command.arg("--ro-bind").arg(file).arg(path);
        }
        for module in TEST_MODULES {
            command
                .arg("--ro-bind")
                .arg(self.module_directory.join(module))
                .arg(format!("/{module}"));
        }
        command
            .arg("--ro-bind")
            .arg(self.directory.path().join("module.so"))
            .arg("/module.so");
        command
            .arg("--ro-bind")
            .arg(state.path().join("control"))
            .arg("/control");
        command
            .arg("--ro-bind")
            .arg(state.path().join("wire"))
            .arg("/wire");
        command
            .arg("--ro-bind")
            .arg(state.path().join("descendant"))
            .arg("/descendant");
        command.args([
            "/helper",
            "--exact",
            ENTRY,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ]);
        let mut process = FixtureProcess::spawn(
            &mut command,
            state.path(),
            &state.path().join("stdout"),
            &state.path().join("stderr"),
            supervised,
        );
        drop(command);
        let deadline = hang_guard::deadline(STALL_GUARD);
        let guard = || hang_guard::remaining(deadline);
        let ending = process.ending();
        let control = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => panic!("PAM fixture control failed: {error}"),
            }
            assert!(
                !process.exited(),
                "private PAM process exited before readiness"
            );
            assert!(
                seeddesk_wait::first_ready(
                    &[
                        (listener.as_fd(), seeddesk_wait::Interest::Readable),
                        (ending.as_fd(), seeddesk_wait::Interest::Readable),
                    ],
                    &guard,
                )
                .unwrap()
                .is_some(),
                "PAM fixture startup stalled"
            );
        };
        let wire = loop {
            match wire_listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => panic!("PAM fixture wire failed: {error}"),
            }
            assert!(
                seeddesk_wait::ready(&wire_listener, seeddesk_wait::Interest::Readable, &guard)
                    .unwrap(),
                "PAM fixture wire startup stalled"
            );
        };
        for stream in [&wire, &control] {
            let remaining = deadline.saturating_duration_since(hang_guard::now());
            assert!(!remaining.is_zero(), "PAM fixture readiness stalled");
            stream.set_read_timeout(Some(remaining)).unwrap();
            stream.set_write_timeout(Some(remaining)).unwrap();
        }
        let mut attempt = PamAttempt {
            state,
            process,
            wire,
            control,
            descendants,
            deadline,
            case: "configured PAM policy".to_owned(),
        };
        attempt.stage(b'L');
        attempt
    }

    fn steps(&self) -> PamAttempt {
        self.start(
            "auth required /module.so steps\naccount required /module.so accept\n",
            1001,
            "seedtest",
            0,
        )
    }

    fn stack(&self, auth: &str, account: &str) -> PamAttempt {
        self.start(
            &format!("auth required /module.so {auth}\naccount required /module.so {account}\n"),
            1001,
            "seedtest",
            0,
        )
    }
}

struct PamAttempt {
    state: tempfile::TempDir,
    process: FixtureProcess,
    wire: UnixStream,
    control: UnixStream,
    descendants: UnixListener,
    deadline: Instant,
    case: String,
}

impl PamAttempt {
    fn stage(&mut self, expected: u8) {
        self.control
            .set_read_timeout(Some(
                self.deadline.saturating_duration_since(hang_guard::now()),
            ))
            .unwrap();
        let mut event = [0];
        self.control
            .read_exact(&mut event)
            .expect("PAM fixture stage did not complete");
        assert_eq!(event[0], expected, "PAM fixture stage order");
    }

    fn release(&mut self) {
        self.control.write_all(&[1]).unwrap();
    }

    fn pass(&mut self, expected: u8) {
        self.stage(expected);
        self.release();
    }

    fn begin_auth(&mut self) {
        self.release(); // launcher readiness was already consumed by start.
        self.pass(b'A');
    }

    fn factors(&mut self) {
        self.begin_auth();
        self.answer(Style::Information, 1, "");
        self.answer(Style::Error, 2, "");
        self.answer(Style::Masked, 3, "fixture-password");
        self.pass(b'B');
        self.answer(Style::Visible, 4, "123456");
        self.pass(b'V');
    }

    fn receive(&mut self) -> Message {
        self.wire
            .set_read_timeout(Some(
                self.deadline.saturating_duration_since(hang_guard::now()),
            ))
            .unwrap();
        let mut size = [0; 4];
        self.wire
            .read_exact(&mut size)
            .expect("PAM wire header did not complete");
        let size = u32::from_be_bytes(size) as usize;
        assert!(size <= WIRE_LIMIT, "PAM wire frame exceeds bound");
        let mut bytes = super::PrivateBytes(vec![0; size]);
        self.wire
            .read_exact(&mut bytes)
            .expect("PAM wire body did not complete");
        serde_json::from_slice(&bytes).expect("invalid PAM frame")
    }

    fn answer(&mut self, style: Style, serial: u64, answer: &str) {
        let Message::Prompt(prompt) = self.receive() else {
            panic!("PAM prompt missing");
        };
        assert_eq!(prompt.style, style);
        assert_eq!(prompt.serial, serial);
        super::helper::write_message(
            &mut self.wire,
            &Message::Response {
                serial,
                response: SessionResponse::copy_of(answer).unwrap(),
            },
        )
        .unwrap();
    }

    fn finish(&mut self, outcome: Outcome) {
        let Message::Finished(actual) = self.receive() else {
            panic!("PAM completion missing");
        };
        assert_eq!(actual, outcome);
        self.finish_status(0);
    }

    fn finish_status(&mut self, expected: u8) {
        self.stage(b'F'); // helper_main returned, duplicate FD still holds EOF.
        let mut status = [0];
        self.control.read_exact(&mut status).unwrap();
        assert_eq!(
            status,
            [expected],
            "helper result disagrees with the expected status"
        );
        self.release();
        self.stage(b'E'); // duplicate closed, exit deliberately still held.
        let mut trailing = [0; 1];
        assert_eq!(
            self.wire.read(&mut trailing).unwrap(),
            0,
            "PAM helper sent trailing output"
        );
        self.release();
        let actual = self.process.finish();
        self.assert_no_leak();
        assert_eq!(
            actual,
            expected as i32,
            "{}: {}",
            self.case,
            self.failure_stderr()
        );
    }

    fn failure_stderr(&self) -> String {
        match fs::read(self.state.path().join("stderr")) {
            Ok(bytes) => {
                // Called only after retirement and the full credential-leak
                // check; a failed helper must not lose its original detail.
                let tail = &bytes[bytes.len().saturating_sub(4096)..];
                format!("helper stderr: {}", String::from_utf8_lossy(tail))
            }
            Err(error) => format!("helper stderr unavailable: {:?}", error.kind()),
        }
    }

    fn assert_no_leak(&self) {
        for file in ["stdout", "stderr"] {
            let bytes = fs::read(self.state.path().join(file)).unwrap();
            assert!(
                !contains_fixture_secret(&bytes),
                "credential appeared in captured PAM output"
            );
        }
    }
}

fn descriptor_stat(fd: i32) -> io::Result<libc::stat> {
    let mut value = std::mem::MaybeUninit::<libc::stat>::uninit();
    if unsafe { libc::fstat(fd, value.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { value.assume_init() })
}

fn retire_helper_wire(duplicate: OwnedFd) -> io::Result<()> {
    let original = descriptor_stat(duplicate.as_raw_fd())?;
    assert_eq!(original.st_mode & libc::S_IFMT, libc::S_IFSOCK);
    match descriptor_stat(0) {
        Ok(current)
            if current.st_dev == original.st_dev
                && current.st_ino == original.st_ino
                && current.st_mode & libc::S_IFMT == libc::S_IFSOCK =>
        {
            // An early refusal never handed FD 0 to helper_main. Otherwise
            // its UnixStream already closed it and another thread may have
            // reused that number: only our still-original socket is ours.
            if unsafe { libc::close(0) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(_) => {}
        Err(error) if error.raw_os_error() == Some(libc::EBADF) => {}
        Err(error) => return Err(error),
    }
    drop(duplicate);
    Ok(())
}

// Libtest subprocess launcher only (production helper has no env/path/UID overrides): runs the
// shared helper path with injected credential handoff because a single-UID namespace cannot switch
// UIDs.
#[test]
#[ignore = "test-owned PAM subprocess entry"]
fn helper_entry() {
    assert!(
        Path::new("/control").exists(),
        "PAM entry requires its private filesystem"
    );
    assert!(!Path::new("/etc/shadow").exists());
    assert!(fs::read_dir("/home").unwrap().next().is_none());
    assert!(fs::read_dir("/run").unwrap().next().is_none());
    assert!(!Path::new(&std::env::var_os("PAM_FIXTURE_OUTER_MARKER").unwrap()).exists());
    for namespace in ["user", "mnt", "pid", "net", "ipc"] {
        use std::os::unix::fs::MetadataExt;
        let outer: u64 = std::env::var(format!("PAM_FIXTURE_OUTER_{namespace}"))
            .unwrap()
            .parse()
            .unwrap();
        assert_ne!(
            fs::metadata(format!("/proc/self/ns/{namespace}"))
                .unwrap()
                .ino(),
            outer,
            "the PAM fixture reused an outer namespace"
        );
    }
    let status = fs::read_to_string("/proc/self/status").unwrap();
    for field in ["CapEff:", "CapPrm:", "CapInh:", "CapAmb:"] {
        assert_eq!(
            u64::from_str_radix(
                status
                    .lines()
                    .find_map(|line| line.strip_prefix(field))
                    .unwrap()
                    .trim(),
                16
            )
            .unwrap(),
            0
        );
    }
    let mut control = UnixStream::connect("/control").unwrap();
    // Connect inside the namespace so Bubblewrap ancestors do not inherit the socket and hold EOF
    // open.
    let wire = UnixStream::connect("/wire").unwrap();
    assert_eq!(unsafe { libc::dup2(wire.as_raw_fd(), 0) }, 0);
    drop(wire);
    std::env::set_var("PAM_FIXTURE_CONTROL_FD", control.as_raw_fd().to_string());
    let duplicate = unsafe { libc::dup(0) };
    assert!(duplicate >= 0);
    let duplicate = unsafe { OwnedFd::from_raw_fd(duplicate) };
    control.write_all(b"L").unwrap();
    let mut reply = [0];
    control.read_exact(&mut reply).unwrap();
    assert_eq!(reply, [1]);
    let result = helper_main_using(
        &[
            HELPER_ARGUMENT.into(),
            std::env::var_os("PAM_FIXTURE_UID").unwrap(),
            std::env::var_os("PAM_FIXTURE_USER").unwrap(),
            "9".into(),
        ],
        |account| {
            if unsafe { libc::getuid() } != 0 || account.uid != 1001 || account.gid != 1001 {
                anyhow::bail!("native PAM fixture identity mismatch");
            }
            Ok(())
        },
    );
    control.write_all(&[b'F', result as u8]).unwrap();
    control.read_exact(&mut reply).unwrap();
    assert_eq!(reply, [1]);
    retire_helper_wire(duplicate).unwrap();
    control.write_all(b"E").unwrap();
    control.read_exact(&mut reply).unwrap();
    assert_eq!(reply, [1]);
    std::process::exit(result);
}

#[test]
#[ignore = "test-owned PAM descriptor retirement entry"]
fn wire_retirement_entry() {
    use std::os::fd::IntoRawFd;

    seeddesk_test_seal::assert_sealed("the PAM descriptor retirement fixture");
    for consumed in [false, true] {
        // Reserve stdin before creating either socket. This dedicated child
        // owns its descriptor table; no parent descriptor is changed.
        let reservation = fs::File::open("/dev/null").unwrap();
        assert_eq!(unsafe { libc::dup2(reservation.as_raw_fd(), 0) }, 0);
        if reservation.as_raw_fd() == 0 {
            let _ = reservation.into_raw_fd();
        }
        let (wire, mut peer) = UnixStream::pair().unwrap();
        assert_eq!(unsafe { libc::dup2(wire.as_raw_fd(), 0) }, 0);
        drop(wire);
        let raw = unsafe { libc::dup(0) };
        assert!(raw > 0);
        let duplicate = unsafe { OwnedFd::from_raw_fd(raw) };
        let reused = if consumed {
            // helper_main takes and drops exactly this original descriptor.
            drop(unsafe { UnixStream::from_raw_fd(0) });
            let file = fs::File::open("/dev/null").unwrap();
            assert_eq!(file.as_raw_fd(), 0, "the reuse must be deterministic");
            Some(file)
        } else {
            None
        };
        peer.set_nonblocking(true).unwrap();
        let mut byte = [0];
        assert_eq!(
            peer.read(&mut byte).unwrap_err().kind(),
            io::ErrorKind::WouldBlock,
            "the held duplicate must still prevent EOF"
        );
        retire_helper_wire(duplicate).unwrap();
        if let Some(mut file) = reused {
            file.metadata()
                .expect("retirement closed a reused descriptor");
            assert_eq!(file.read(&mut byte).unwrap(), 0);
        } else {
            assert_eq!(
                descriptor_stat(0).err().unwrap().raw_os_error(),
                Some(libc::EBADF)
            );
        }
        assert_eq!(
            peer.read(&mut byte).unwrap(),
            0,
            "original wire did not close"
        );
    }
}

#[test]
fn helper_retirement_preserves_reused_stdin_and_closes_an_unconsumed_wire() {
    seeddesk_test_seal::seal_test!();
    use seeddesk_test_seal::process::{OwnedProcess, ProcessSpec};

    let directory = tempfile::tempdir().unwrap();
    let errors = directory.path().join("stderr");
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt captures a child's output, read after it exits
    let spec = ProcessSpec::new(std::env::current_exe().unwrap(), directory.path())
        .arg("--exact")
        .arg(WIRE_ENTRY)
        .arg("--ignored")
        .arg("--nocapture")
        .arg("--test-threads=1")
        .env(
            seeddesk_test_seal::SEALED_TEST_ENV,
            std::env::var_os(seeddesk_test_seal::SEALED_TEST_ENV).unwrap(),
        )
        .stdout(
            fs::File::create(directory.path().join("stdout"))
                .unwrap()
                .into(),
        )
        .stderr(fs::File::create(&errors).unwrap().into());
    let mut owner = OwnedProcess::spawn_held(spec).unwrap();
    owner.release().unwrap();
    let state = owner.finish().unwrap();
    assert!(state.complete && !state.cancelled);
    assert_eq!(
        state.exit_code,
        Some(0),
        "{}",
        fs::read_to_string(errors).unwrap()
    );
}

#[test]
fn private_real_pam_accepts_the_full_conversation_and_reaps_the_helper() {
    seeddesk_test_seal::seal_test!();
    let fixture = PamFixture::new();
    let mut attempt = fixture.steps();
    attempt.factors();
    for stage in b"CKD" {
        attempt.pass(*stage);
    }
    attempt.finish(Outcome::Accepted);
}

#[test]
fn real_helper_uses_system_overrides_and_the_private_confdir() {
    seeddesk_test_seal::seal_test!();
    let fixture = PamFixture::new();
    let permit = "auth required /pam_permit.so\naccount required /pam_permit.so\n";
    let deny = "auth required /pam_deny.so\naccount required /pam_deny.so\n";
    for source in [
        super::PAM_SERVICE_PATH,
        super::helper::VENDOR_PAM_SERVICE_PATH,
        super::PRIVATE_PAM_SERVICE_PATH,
    ] {
        let mut config = AttemptConfig::policy(permit);
        config.service_path = source;
        // Contradictory lower-priority policies prove the chosen source; an
        // ordinary named lookup cannot see a private permit policy.
        if source != super::PRIVATE_PAM_SERVICE_PATH {
            config
                .extra_policies
                .push((super::PRIVATE_PAM_SERVICE_PATH, deny));
        }
        if source == super::PAM_SERVICE_PATH {
            config
                .extra_policies
                .push((super::helper::VENDOR_PAM_SERVICE_PATH, deny));
        }
        config.extra_policies.push(("/etc/pam.d/other", deny));
        let mut attempt = fixture.start_configured(config);
        attempt.release();
        attempt.finish(Outcome::Accepted);
    }
    // Each chosen source is subject to the same checks. A permissive other
    // or lower-priority private policy cannot rescue unsafe configuration.
    for source in [
        super::PAM_SERVICE_PATH,
        super::helper::VENDOR_PAM_SERVICE_PATH,
        super::PRIVATE_PAM_SERVICE_PATH,
    ] {
        for invalid in ["empty", "symlink", "writable-file", "writable-parent"] {
            let mut config = AttemptConfig::policy(if invalid == "empty" { "" } else { permit });
            config.service_path = source;
            config.symlink = invalid == "symlink";
            if invalid == "writable-file" {
                config.service_mode = 0o666;
            }
            if invalid == "writable-parent" {
                config.directory_mode = 0o777;
            }
            if source != super::PRIVATE_PAM_SERVICE_PATH {
                config
                    .extra_policies
                    .push((super::PRIVATE_PAM_SERVICE_PATH, permit));
            }
            config.extra_policies.extend([
                ("/etc/pam.d/other", permit),
                ("/var/lib/seeddesk/pam/other", permit),
            ]);
            let mut attempt = fixture.start_configured(config);
            attempt.release();
            attempt.finish_status(1);
        }
    }
    // Likewise a missing private service must not use even a permissive other.
    let mut config = AttemptConfig::policy(permit);
    config.policy = None;
    config
        .extra_policies
        .push(("/var/lib/seeddesk/pam/other", permit));
    let mut attempt = fixture.start_configured(config);
    attempt.release();
    attempt.finish_status(1);
}

#[test]
fn confdir_includes_are_absolute_or_private_and_never_fall_back_to_etc() {
    seeddesk_test_seal::seal_test!();
    let fixture = PamFixture::new();
    let permit = "auth required /pam_permit.so\naccount required /pam_permit.so\n";
    let deny = "auth required /pam_deny.so\naccount required /pam_deny.so\n";
    for (policy, local, expected) in [
        (
            "auth include /etc/pam.d/common-auth\naccount include /etc/pam.d/common-account\n",
            None,
            Outcome::Accepted,
        ),
        (
            "auth include common-auth\naccount include common-account\n",
            Some(permit),
            Outcome::Accepted,
        ),
        (
            "auth include common-auth\naccount include common-account\n",
            Some(deny),
            Outcome::Rejected {
                retry_after_micros: 0,
            },
        ),
        (
            "auth include common-auth\naccount include common-account\n",
            None,
            super::helper::fault(Fault::Unreadable),
        ),
    ] {
        let mut config = AttemptConfig::policy(policy);
        config.service_path = super::PRIVATE_PAM_SERVICE_PATH;
        config.extra_policies = vec![
            ("/etc/pam.d/common-auth", permit),
            ("/etc/pam.d/common-account", permit),
        ];
        if let Some(local) = local {
            config.extra_policies.extend([
                ("/var/lib/seeddesk/pam/common-auth", local),
                ("/var/lib/seeddesk/pam/common-account", local),
            ]);
        }
        let mut attempt = fixture.start_configured(config);
        attempt.release();
        if policy.starts_with("auth include common-auth") && local.is_none() {
            // The private confdir cannot find this include. Refuse before
            // PAM rather than discovering it during authentication.
            attempt.answer(Style::Error, 1, "");
        }
        attempt.finish(expected);
    }
}

#[test]
fn real_pam_refusals_preserve_account_and_conversation_boundaries() {
    seeddesk_test_seal::seal_test!();
    let fixture = PamFixture::new();
    for (account, fault) in [
        ("deny", Fault::AccountRefused),
        ("expired", Fault::TokenExpired),
        ("change-user", Fault::AccountRefused),
    ] {
        let mut attempt = fixture.stack("steps", account);
        attempt.case = format!("account {account}");
        attempt.factors();
        for stage in b"CKD" {
            attempt.pass(*stage);
        }
        attempt.finish(super::helper::fault(fault));
    }
    for (auth, fault) in [
        ("change-user", Fault::AccountRefused),
        ("oversized", Fault::Unreadable),
        ("unsupported", Fault::Unreadable),
        ("ignore-null-response-error", Fault::Unreadable),
        ("maxtries", Fault::AttemptsExceeded),
    ] {
        let mut attempt = fixture.stack(auth, "accept");
        attempt.case = format!("authentication {auth}");
        attempt.begin_auth();
        attempt.pass(b'D');
        attempt.finish(super::helper::fault(fault));
    }
    let mut attempt = fixture.steps();
    attempt.case = "rejected credential".to_owned();
    attempt.begin_auth();
    attempt.answer(Style::Information, 1, "");
    attempt.answer(Style::Error, 2, "");
    attempt.answer(Style::Masked, 3, "not-the-fixture-secret");
    attempt.pass(b'B');
    attempt.pass(b'D');
    attempt.finish(Outcome::Rejected {
        retry_after_micros: 0,
    });
}

#[test]
fn production_helper_refuses_unprotected_policy_and_identity_before_pam() {
    seeddesk_test_seal::seal_test!();
    let fixture = PamFixture::new();
    let policy = "auth required /module.so steps\naccount required /module.so accept\n";
    let mut cases = Vec::new();
    for (uid, user, namespace_uid) in [
        (0, "root", 0),
        (1001, "root", 0),
        (9999, "seedtest", 0),
        (1001, "seedtest", 1000),
    ] {
        let mut config = AttemptConfig::policy(policy);
        config.uid = uid;
        config.user = user;
        config.namespace_uid = namespace_uid;
        cases.push(config);
    }
    for rules in [
        None,
        Some(""),
        Some("auth required /module.so steps\n"),
        Some("account required /module.so accept\n"),
    ] {
        let mut config = AttemptConfig::policy(policy);
        config.policy = rules;
        cases.push(config);
    }
    for mode in [0o664, 0o646] {
        let mut config = AttemptConfig::policy(policy);
        config.service_mode = mode;
        cases.push(config);
    }
    let mut config = AttemptConfig::policy(policy);
    config.directory_mode = 0o775;
    cases.push(config);
    let mut config = AttemptConfig::policy(policy);
    config.symlink = true;
    cases.push(config);
    for config in cases {
        let mut attempt = fixture.start_configured(config);
        attempt.release();
        attempt.finish_status(1); // No auth-entry event or final frame is permitted.
    }
    let mut attempt = fixture.start(
        "auth required /missing-module.so\naccount required /module.so accept\n",
        1001,
        "seedtest",
        0,
    );
    attempt.release();
    attempt.finish(super::helper::fault(Fault::Unreadable));
    for (policy, detail) in [
        ("auth include missing-service\naccount required /module.so accept\n", "missing-service"),
        ("auth optional [pam_faillock.so] authfail\nauth required /module.so accept\naccount required /module.so accept\n", "pam_faillock.so"),
    ] {
        let mut attempt = fixture.start(policy, 1001, "seedtest", 0);
        attempt.release();
        let Message::Prompt(prompt) = attempt.receive() else { panic!("policy repair missing"); };
        assert_eq!(prompt.style, Style::Error);
        assert_eq!(prompt.serial, 1);
        assert!(prompt.text.contains(detail) && prompt.text.contains("docs/agents/reference/UNLOCKING.md"));
        super::helper::write_message(&mut attempt.wire, &Message::Response { serial: 1, response: SessionResponse::empty() }).unwrap();
        attempt.finish(super::helper::fault(Fault::Unreadable));
    }
}

#[test]
fn stale_replies_cannot_be_accepted_even_by_a_module_ignoring_the_error() {
    seeddesk_test_seal::seal_test!();
    let fixture = PamFixture::new();
    for auth in ["steps", "ignore-conversation-error"] {
        let mut attempt = fixture.stack(auth, "accept");
        attempt.begin_auth();
        let Message::Prompt(prompt) = attempt.receive() else {
            panic!("PAM prompt missing");
        };
        super::helper::write_message(
            &mut attempt.wire,
            &Message::Response {
                serial: prompt.serial + 1,
                response: SessionResponse::empty(),
            },
        )
        .unwrap();
        attempt.pass(b'B');
        attempt.pass(b'D');
        attempt.finish(super::helper::fault(Fault::Unreadable));
    }
}

#[test]
fn truncated_and_oversized_replies_fault_through_the_real_conversation() {
    seeddesk_test_seal::seal_test!();
    let fixture = PamFixture::new();
    for partial in [
        vec![0, 0],
        ((WIRE_LIMIT + 1) as u32).to_be_bytes().to_vec(),
        vec![0, 0, 0, 3, b'{'],
    ] {
        let mut attempt = fixture.steps();
        attempt.begin_auth();
        assert!(matches!(attempt.receive(), Message::Prompt(_)));
        attempt.wire.write_all(&partial).unwrap();
        attempt.wire.shutdown(std::net::Shutdown::Write).unwrap();
        attempt.pass(b'B');
        attempt.pass(b'D');
        attempt.finish(super::helper::fault(Fault::Unreadable));
    }
}

#[test]
fn disconnect_unwinds_pam_and_crash_requires_its_actual_nonzero_exit() {
    seeddesk_test_seal::seal_test!();
    let fixture = PamFixture::new();
    let mut attempt = fixture.steps();
    attempt.begin_auth();
    assert!(matches!(attempt.receive(), Message::Prompt(_)));
    attempt.wire.shutdown(std::net::Shutdown::Both).unwrap();
    attempt.pass(b'B');
    attempt.pass(b'D');
    attempt.finish_status(1);
    let mut attempt = fixture.stack("crash", "accept");
    attempt.begin_auth();
    assert_eq!(attempt.process.finish(), 23);
    let mut trailing = [0];
    assert_eq!(attempt.wire.read(&mut trailing).unwrap(), 0);
    assert_eq!(attempt.control.read(&mut trailing).unwrap(), 0);
    attempt.assert_no_leak();
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Schedule {
    DelayedSuccess,
    TimeoutBeforeFinal,
    TimeoutAfterFinal,
    TimeoutAfterEof,
    CancelAtMasked,
    CancelAfterFinal,
}

/// A transparent wire relay that makes fragmentation an observed schedule.
/// Each next fragment is withheld until the production supervisor reports
/// consuming the previous one; kernel coalescing cannot erase this schedule.
struct FragmentedWire {
    helper: UnixStream,
    supervisor: UnixStream,
    pending: super::PrivateBytes,
    sent: usize,
    frame_size: Option<usize>,
    helper_eof: bool,
    disconnected: bool,
    fragments: usize,
}

impl FragmentedWire {
    fn new(helper: UnixStream, supervisor: UnixStream) -> Self {
        for stream in [&helper, &supervisor] {
            stream.set_write_timeout(Some(STALL_GUARD)).unwrap();
        }
        Self {
            helper,
            supervisor,
            pending: super::PrivateBytes(Vec::new()),
            sent: 0,
            frame_size: None,
            helper_eof: false,
            disconnected: false,
            fragments: 0,
        }
    }

    fn read_available(stream: &UnixStream, bytes: &mut [u8]) -> Option<usize> {
        let count = unsafe {
            libc::recv(
                stream.as_raw_fd(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
                libc::MSG_DONTWAIT,
            )
        };
        if count >= 0 {
            return Some(count as usize);
        }
        let error = std::io::Error::last_os_error();
        assert!(
            matches!(
                error.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
            ),
            "PAM relay read failed"
        );
        None
    }

    fn wake(&self) -> Option<std::os::fd::RawFd> {
        (!self.disconnected && !self.helper_eof && self.frame_size.is_none())
            .then(|| self.helper.as_raw_fd())
    }

    fn send_fragment(&mut self) {
        let Some(size) = self.frame_size else {
            return;
        };
        let end = match self.sent {
            0 => 1,
            1 => 3,
            _ => size,
        };
        self.supervisor
            .write_all(&self.pending[self.sent..end])
            .unwrap();
        self.sent = end;
        self.fragments += 1;
    }

    fn observe(&mut self, observation: super::supervisor::Observation) {
        if let super::supervisor::Observation::Buffered(count) = observation {
            assert_eq!(
                count, self.sent,
                "the supervisor did not consume the held fragment"
            );
            if Some(self.sent) == self.frame_size {
                super::zero_bytes(&mut self.pending);
                self.pending.clear();
                self.frame_size = None;
                self.sent = 0;
            } else {
                self.send_fragment();
            }
        }
        if self.disconnected {
            return;
        }
        let mut bytes = super::PrivateBytes(vec![0; 4096]);
        if let Some(count) = Self::read_available(&self.supervisor, &mut bytes) {
            if count == 0 {
                self.disconnected = true;
                let _ = self.helper.shutdown(std::net::Shutdown::Both);
                return;
            }
            self.helper.write_all(&bytes[..count]).unwrap();
        }
        if self.frame_size.is_none() && !self.helper_eof {
            if let Some(count) = Self::read_available(&self.helper, &mut bytes) {
                if count == 0 {
                    self.helper_eof = true;
                } else {
                    self.pending.extend_from_slice(&bytes[..count]);
                }
            }
            assert!(self.pending.len() <= WIRE_LIMIT + 4);
            if self.pending.len() >= 4 {
                let size = u32::from_be_bytes(self.pending[..4].try_into().unwrap()) as usize + 4;
                assert!(size <= WIRE_LIMIT + 4);
                if self.pending.len() >= size {
                    assert_eq!(
                        self.pending.len(),
                        size,
                        "helper emitted overlapping frames"
                    );
                    self.frame_size = Some(size);
                    self.send_fragment();
                }
            }
        }
        if self.helper_eof && self.pending.is_empty() {
            let _ = self.supervisor.shutdown(std::net::Shutdown::Write);
        }
    }
}

fn supervised_attempt(
    fixture: &PamFixture,
    clock: &crate::clock::harness::HarnessClock,
    schedule: Schedule,
) {
    use super::supervisor::{self, Control, Observation, TestTurn, Update};

    let mut config = AttemptConfig::policy(
        "auth required /module.so steps\naccount required /module.so accept\n",
    );
    config.supervised = true;
    let PamAttempt {
        state,
        mut process,
        wire,
        mut control,
        deadline,
        ..
    } = fixture.start_configured(config);
    let (supervisor_wire, relay_wire) = UnixStream::pair().unwrap();
    let mut relay = FragmentedWire::new(wire, relay_wire);
    let helper_birth = peer_birth(&control);
    control.set_nonblocking(true).unwrap();
    let (sender, receiver) = seeddesk_wait::sync_channel(1).unwrap();
    let mut trace = Vec::new();
    let mut control_ended = false;
    let mut held = None;
    let mut buffered = Vec::new();
    let mut waiting_turn = 0_u64;
    let mut released = Vec::new();
    let mut final_seen = false;
    let mut eof_seen = false;
    let mut cancelled = false;
    let mut helper_return = None;
    // Complete fallible setup while FixtureProcess still owns cancellation.
    // supervise_fixture wraps this actual child immediately on entry.
    let child = process.take_child();
    let pid = child.id();
    let outcome = supervisor::supervise_fixture(
        child,
        supervisor_wire,
        &receiver,
        &mut |update| {
            let Update::Prompt(prompt) = update else {
                panic!("unexpected supervisor update");
            };
            if schedule == Schedule::CancelAtMasked && prompt.style == Style::Masked {
                sender.send(Control::Cancel).unwrap();
            } else {
                let answer = match prompt.style {
                    Style::Masked => "fixture-password",
                    Style::Visible => "123456",
                    _ => "",
                };
                sender
                    .send(Control::Respond {
                        serial: prompt.serial,
                        response: SessionResponse::copy_of(answer).unwrap(),
                    })
                    .unwrap();
            }
            true
        },
        &mut |observation| {
            assert!(!hang_guard::passed(deadline), "supervised real PAM stalled");
            relay.observe(observation);
            match observation {
                Observation::Started => control.write_all(&[1]).unwrap(),
                Observation::Final => {
                    final_seen = true;
                    if schedule == Schedule::TimeoutAfterFinal {
                        clock.advance(super::helper::TIMEOUT + Duration::from_secs(1));
                    }
                    if schedule == Schedule::CancelAfterFinal {
                        sender.send(Control::Cancel).unwrap();
                    }
                }
                Observation::Eof => {
                    eof_seen = true;
                    if schedule == Schedule::TimeoutAfterEof {
                        clock.advance(super::helper::TIMEOUT + Duration::from_secs(1));
                    }
                }
                Observation::Cancelled => cancelled = true,
                Observation::Waiting => waiting_turn += 1,
                _ => {}
            }
            let mut bytes = [0; 16];
            loop {
                match control.read(&mut bytes) {
                    Ok(0) => {
                        control_ended = true;
                        break;
                    }
                    Ok(count) => buffered.extend_from_slice(&bytes[..count]),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(error) => panic!("PAM control failed: {error}"),
                }
            }
            if held.is_none() && !buffered.is_empty() {
                let phase = buffered[0];
                let size = if phase == b'F' { 2 } else { 1 };
                if buffered.len() >= size {
                    trace.push(phase);
                    if phase == b'F' {
                        helper_return = Some(buffered[1]);
                    }
                    buffered.drain(..size);
                    match phase {
                        b'A' | b'B' | b'V' | b'C' | b'K' => control.write_all(&[1]).unwrap(),
                        b'D' | b'F' | b'E' => held = Some((phase, waiting_turn)),
                        _ => panic!("unexpected native PAM phase"),
                    }
                }
            }
            if let Some((phase, since)) = held {
                // The observer has to see the supervisor reach a later waiting
                // turn while each producer is held. An early result omits a
                // required release and fails the test, regardless of scheduling.
                if waiting_turn > since {
                    if phase == b'D' && schedule == Schedule::TimeoutBeforeFinal {
                        assert!(!final_seen);
                        clock.advance(super::helper::TIMEOUT + Duration::from_secs(1));
                    } else if (phase == b'F' && schedule == Schedule::TimeoutAfterFinal)
                        || (phase == b'E' && schedule == Schedule::TimeoutAfterEof)
                    {
                        // The deadline is checked on the next loop turn. Keep
                        // the missing completion prerequisite held through the
                        // current turn's final Waiting observation as well.
                    } else if phase == b'D'
                        || (phase == b'F' && (final_seen || cancelled))
                        || (phase == b'E' && (eof_seen || cancelled))
                    {
                        if phase == b'D' {
                            assert!(!final_seen);
                        }
                        control.write_all(&[1]).unwrap();
                        released.push(phase);
                        held = None;
                    }
                }
            }
            // Observer drives supervisor/helper byte movement: wakes on active relay/phase
            // descriptors and forces an immediate turn when a held producer still owes a later turn
            // or a full phase (2 bytes for 'F', 1 otherwise) is buffered.
            let phase_waits = buffered
                .first()
                .is_some_and(|phase| buffered.len() >= if *phase == b'F' { 2 } else { 1 });
            TestTurn {
                wakes: [relay.wake(), (!control_ended).then(|| control.as_raw_fd())]
                    .into_iter()
                    .flatten()
                    .collect(),
                again: held.is_some_and(|(_, since)| waiting_turn <= since)
                    || (held.is_none() && phase_waits),
            }
        },
    )
    .expect("real PAM supervision failed");
    let expected = match schedule {
        Schedule::DelayedSuccess => Outcome::Accepted,
        Schedule::CancelAtMasked | Schedule::CancelAfterFinal => {
            super::helper::fault(Fault::Cancelled)
        }
        _ => super::helper::fault(Fault::TimedOut),
    };
    assert_eq!(outcome, expected);
    assert_eq!(
        unsafe { libc::waitpid(pid as i32, std::ptr::null_mut(), libc::WNOHANG) },
        -1
    );
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ECHILD)
    );
    // The helper has ended once its pidfd says so. Reaping it is for
    // whoever adopted it, so a zombie has ended too.
    let cleanup = hang_guard::deadline(STALL_GUARD);
    if let Some(helper) = seeddesk_wait::Process::pin(helper_birth.pid).unwrap() {
        // Pinned only if it is still the helper; a reused PID is not.
        if helper_birth.exists() {
            assert!(
                helper.wait(&|| hang_guard::remaining(cleanup)).unwrap(),
                "PAM helper survived supervisor retirement"
            );
        }
    }
    match schedule {
        Schedule::DelayedSuccess => {
            assert_eq!(trace, b"ABVCKDFE");
            assert_eq!(released, b"DFE");
            assert_eq!(helper_return, Some(0));
            assert_eq!(
                relay.fragments, 15,
                "four prompts and the final result each require three consumed fragments"
            );
        }
        Schedule::CancelAtMasked => {
            assert!(cancelled);
            assert_eq!(trace, b"ABDFE");
            assert_eq!(helper_return, Some(1));
        }
        Schedule::CancelAfterFinal => {
            assert!(cancelled && final_seen);
            assert_eq!(trace, b"ABVCKDFE");
            assert_eq!(helper_return, Some(0));
        }
        Schedule::TimeoutBeforeFinal => assert!(!final_seen && trace.ends_with(b"D")),
        Schedule::TimeoutAfterFinal => {
            assert!(final_seen && !eof_seen && !released.contains(&b'F'));
        }
        Schedule::TimeoutAfterEof => assert!(final_seen && eof_seen && !released.contains(&b'E')),
    }
    for file in ["stdout", "stderr"] {
        assert!(
            !contains_fixture_secret(&fs::read(state.path().join(file)).unwrap()),
            "credential appeared in captured PAM output"
        );
    }
}

fn contains_fixture_secret(bytes: &[u8]) -> bool {
    [b"fixture-password".as_slice(), b"123456"]
        .iter()
        .any(|secret| bytes.windows(secret.len()).any(|part| part == *secret))
}

#[test]
fn real_supervision_distinguishes_final_frame_eof_exit_and_controlled_time() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let clock = crate::clock::harness::HarnessClock::install(directory.path());
    clock.opt_in_watchdog(crate::clock::Watchdog::named("authentication.pam_helper"));
    let fixture = PamFixture::new();
    for schedule in [
        Schedule::DelayedSuccess,
        Schedule::TimeoutBeforeFinal,
        Schedule::TimeoutAfterFinal,
        Schedule::TimeoutAfterEof,
        Schedule::CancelAtMasked,
        Schedule::CancelAfterFinal,
    ] {
        supervised_attempt(&fixture, clock, schedule);
    }
}

#[test]
fn a_credential_leak_is_detected_without_printing_its_contents() {
    assert!(!contains_fixture_secret(
        b"helper returned; socket EOF; exit zero"
    ));
    let mut captured = b"diagnostic ".to_vec();
    captured.extend_from_slice(b"fixture-password");
    assert!(
        contains_fixture_secret(&captured),
        "the injected credential leak was not detected"
    );
    super::zero_bytes(&mut captured);
}

fn peer_birth(stream: &UnixStream) -> seeddesk_test_seal::process::Birth {
    let mut credentials = std::mem::MaybeUninit::<libc::ucred>::zeroed();
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    assert_eq!(
        unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                credentials.as_mut_ptr().cast(),
                &mut size,
            )
        },
        0
    );
    seeddesk_test_seal::process::Birth::read(unsafe { credentials.assume_init().pid } as u32)
        .unwrap()
}

fn accept_control(listener: &UnixListener, deadline: Instant) -> UnixStream {
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_read_timeout(Some(STALL_GUARD)).unwrap();
                return stream;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => panic!("PAM ownership channel failed: {error}"),
        }
        assert!(
            seeddesk_wait::ready(listener, seeddesk_wait::Interest::Readable, &|| {
                hang_guard::remaining(deadline)
            })
            .unwrap(),
            "PAM ownership readiness stalled"
        );
    }
}

#[test]
#[ignore = "test-owned abrupt PAM parent entry"]
fn owner_entry() {
    seeddesk_test_seal::assert_sealed("the PAM owner-death fixture");
    let mut report = UnixStream::connect(std::env::var_os("PAM_OWNER_REPORT").unwrap()).unwrap();
    let fixture = PamFixture::new();
    let mut attempt = fixture.stack("detached", "accept");
    attempt.begin_auth();
    attempt.stage(b'T');
    let mut descendant = accept_control(&attempt.descendants, attempt.deadline);
    let mut ready = [0];
    descendant.read_exact(&mut ready).unwrap();
    assert_eq!(ready, *b"R");
    let FixtureProcess::Owned(owner) = &mut attempt.process else {
        panic!("PAM owner missing");
    };
    let reports = owner.reports().try_clone_to_owned().unwrap();
    let principal = loop {
        if let Some(birth) = owner.snapshot().unwrap().principal {
            break birth;
        }
        assert!(
            seeddesk_wait::ready(&reports, seeddesk_wait::Interest::Readable, &|| {
                hang_guard::remaining(attempt.deadline)
            })
            .unwrap(),
            "PAM ownership birth stalled"
        );
    };
    for birth in [
        owner.supervisor(),
        principal,
        peer_birth(&attempt.control),
        peer_birth(&descendant),
    ] {
        report.write_all(&(birth.pid as u64).to_be_bytes()).unwrap();
        report.write_all(&birth.start_ticks.to_be_bytes()).unwrap();
    }
    // The outside test kills this exact parent while both the helper and its
    // detached module child are positively known to be waiting for release.
    report.read_exact(&mut ready).unwrap();
    panic!("the owner-death parent was released instead of killed");
}

#[test]
fn abrupt_parent_death_retires_the_real_pam_namespace_and_detached_module_child() {
    seeddesk_test_seal::seal_test!();
    use seeddesk_test_seal::process::{Birth, OwnedProcess, ProcessSpec};
    let directory = tempfile::tempdir().unwrap();
    let address = directory.path().join("owner-report");
    let listener = UnixListener::bind(&address).unwrap();
    listener.set_nonblocking(true).unwrap();
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt captures a child's output, read after it exits
    let spec = ProcessSpec::new(std::env::current_exe().unwrap(), directory.path())
        .arg("--exact")
        .arg("authentication::native::owner_entry")
        .arg("--ignored")
        .arg("--nocapture")
        .arg("--test-threads=1")
        .env(
            seeddesk_test_seal::SEALED_TEST_ENV,
            std::env::var_os(seeddesk_test_seal::SEALED_TEST_ENV).unwrap(),
        )
        .env("PAM_OWNER_REPORT", &address)
        .stdout(
            fs::File::create(directory.path().join("stdout"))
                .unwrap()
                .into(),
        )
        .stderr(
            fs::File::create(directory.path().join("stderr"))
                .unwrap()
                .into(),
        );
    let mut owner = OwnedProcess::spawn_held(spec).unwrap();
    owner.release().unwrap();
    let mut report = accept_control(&listener, hang_guard::deadline(STALL_GUARD));
    let mut bytes = [0; 64];
    report.read_exact(&mut bytes).unwrap();
    let births: Vec<_> = bytes
        .as_chunks::<16>()
        .0
        .iter()
        .map(|record| Birth {
            pid: u64::from_be_bytes(record[..8].try_into().unwrap())
                .try_into()
                .unwrap(),
            start_ticks: u64::from_be_bytes(record[8..].try_into().unwrap()),
        })
        .collect();
    // These receipts use the inner owner's PID coordinates. Authenticate their
    // ancestry and pin each incarnation while its explicit barrier holds it.
    let identities: Vec<_> = births
        .into_iter()
        .map(|birth| owner.pin_descendant(birth).unwrap())
        .collect();
    assert!(
        identities
            .iter()
            .all(|identity| !identity.exited().unwrap()),
        "PAM tree was not ready before parent death"
    );
    let principal = owner.snapshot().unwrap().principal.unwrap();
    let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, principal.pid, 0) };
    assert!(raw >= 0);
    let descriptor = unsafe { OwnedFd::from_raw_fd(raw as i32) };
    assert!(principal.exists());
    assert_eq!(
        unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                descriptor.as_raw_fd(),
                libc::SIGKILL,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        },
        0
    );
    let retired = owner.finish().unwrap();
    assert_eq!(retired.exit_code, Some(-libc::SIGKILL));
    assert!(retired.complete);
    for identity in identities {
        identity
            .wait_retired()
            .expect("PAM descendant survived its owner");
    }
    assert!(!principal.exists());
    for file in ["stdout", "stderr"] {
        assert!(
            !contains_fixture_secret(&fs::read(directory.path().join(file)).unwrap()),
            "credential leaked from PAM cleanup"
        );
    }
}
