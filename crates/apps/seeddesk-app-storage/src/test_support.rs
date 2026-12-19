//! Owned filesystem and process resources for application tests.

use std::fs;
use std::io::{Read, Seek, SeekFrom};
#[cfg(any(test, feature = "test-support"))]
use std::path::Path;
use std::path::PathBuf;
use std::process::{Command, ExitStatus};
use std::sync::atomic::{AtomicU64, Ordering};

pub struct Directory {
    pub path: PathBuf,
}

impl Directory {
    pub fn new(category: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let parent = crate::test_scratch_root(category);
        crate::making_test_scratch(|| {
            fs::create_dir_all(&parent).expect("create the test output directory");
            loop {
                let path = parent.join(NEXT.fetch_add(1, Ordering::Relaxed).to_string());
                match fs::create_dir(&path) {
                    Ok(()) => return Self { path },
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(error) => panic!("create a private test directory: {error}"),
                }
            }
        })
    }
}

impl Directory {
    pub fn join(&self, relative: impl AsRef<std::path::Path>) -> PathBuf {
        self.path.join(relative)
    }

    pub fn write(&self, relative: impl AsRef<std::path::Path>, contents: impl AsRef<[u8]>) {
        let path = self.path.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create a test file's directory");
        }
        seeddesk_atomic_file::write(path, contents).expect("write a test file");
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        crate::remove_test_scratch(&self.path);
    }
}

/// Scratch root for `category`: under the Rust test runtime's per-process directory when managed,
/// or the system temp directory for unmanaged test executables.
pub fn scratch_root(category: &str) -> PathBuf {
    crate::test_scratch_root(category)
}

pub fn scratch_directory(category: &str, name: &str) -> PathBuf {
    crate::test_scratch_directory(category, name)
}

/// Remove a directory made under [`scratch_root`], and the directories above
/// it that its removal left empty.
pub fn remove_scratch(path: &std::path::Path) {
    crate::remove_test_scratch(path);
}

/// Restore access before the owning directory is removed, including on panic.
#[cfg(any(test, feature = "test-support"))]
pub struct Permissions {
    path: PathBuf,
    original: fs::Permissions,
}

#[cfg(any(test, feature = "test-support"))]
impl Permissions {
    pub fn set(path: &Path, mode: u32) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let guard = Self {
            path: path.to_owned(),
            original: fs::metadata(path)
                .expect("read fixture permissions")
                .permissions(),
        };
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .expect("set fixture permissions");
        guard
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for Permissions {
    fn drop(&mut self) {
        let restored = fs::set_permissions(&self.path, self.original.clone());
        if !std::thread::panicking() {
            restored.expect("restore access before cleaning up the fixture");
        }
    }
}

const ISOLATED_TEST: &str = "SEEDDESK_ISOLATED_TEST";
const ISOLATED_ROOT: &str = "SEEDDESK_ISOLATED_TEST_ROOT";
const ISOLATED_VOLUME: &str = "SEEDDESK_ISOLATED_TEST_VOLUME";

/// A private session installed before the test executable starts. The parent
/// owns its files until the child exits; the child only uses these paths.
pub struct TestEnvironment {
    pub root: PathBuf,
    pub home: PathBuf,
    /// A filesystem of the child's own, mounted where no other process sees
    /// it, when the test asked for one with [`isolated_test_on_a_volume`].
    pub volume: Option<PathBuf>,
}

struct SessionFixture(Directory);

impl SessionFixture {
    fn new(category: &str) -> Self {
        let fixture = Self(Directory::new(category));
        for directory in [
            "home/.config",
            "home/.local/share",
            "home/.local/state",
            "home/.cache",
            "etc-xdg",
            "share",
            "runtime",
        ] {
            fs::create_dir_all(fixture.0.path.join(directory)).expect("create a private session");
        }
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            fixture.0.path.join("runtime"),
            fs::Permissions::from_mode(0o700),
        )
        .expect("make the private runtime directory accessible only to its user");
        fixture
    }

    fn command(&self, test: &str) -> Command {
        let root = &self.0.path;
        let home = root.join("home");
        let mut command = Command::new(std::env::current_exe().expect("find the test executable"));
        command
            .args(["--exact", test, "--nocapture", "--test-threads=1"])
            .env(ISOLATED_TEST, test)
            .env(ISOLATED_ROOT, root)
            .env_remove(ISOLATED_VOLUME)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_CONFIG_DIRS", root.join("etc-xdg"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_DATA_DIRS", root.join("share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_RUNTIME_DIR", root.join("runtime"))
            .env("XDG_CURRENT_DESKTOP", "SeedDesk");
        command
    }

    fn run(&self, command: &mut Command) -> ExitStatus {
        // The outer libtest is the only result publisher. A child's harness
        // and arbitrary test output must never share its stdout or stderr.
        // Regular files also let the owner wait without pipe backpressure.
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt captures a child's output, read after it exits
        command
            .stdout(fs::File::create(self.0.path.join("stdout")).expect("capture child stdout"))
            .stderr(fs::File::create(self.0.path.join("stderr")).expect("capture child stderr"));
        let mut child = command
            .spawn()
            .expect("start the test in its private session");
        // This fixture owns one test process. Tests that spawn helpers still
        // own those helpers' lifetimes, as in the ordinary libtest harness.
        let owned = crate::child::ReapChild(&mut child);
        owned.0.wait().expect("wait for the private session test")
    }

    fn diagnostics(&self) -> String {
        const TAIL_BYTES: u64 = 8 * 1024;
        let mut diagnostics = String::new();
        for stream in ["stdout", "stderr"] {
            let tail = (|| -> std::io::Result<_> {
                let mut file = fs::File::open(self.0.path.join(stream))?;
                let omitted = file.metadata()?.len().saturating_sub(TAIL_BYTES);
                file.seek(SeekFrom::Start(omitted))?;
                let mut bytes = Vec::new();
                file.take(TAIL_BYTES).read_to_end(&mut bytes)?;
                Ok((omitted != 0, bytes))
            })();
            match tail {
                Ok((omitted, bytes)) => {
                    if omitted {
                        diagnostics
                            .push_str(&format!("    [child {stream}] [earlier output omitted]\n"));
                    }
                    let text = String::from_utf8_lossy(&bytes)
                        .replace("\r\n", "\n")
                        .replace('\r', "\n");
                    // Even a child's forged libtest line in a failure report
                    // is diagnostic text, never another parent test result.
                    for line in text.lines() {
                        diagnostics.push_str(&format!("    [child {stream}] {line}\n"));
                    }
                }
                Err(error) => diagnostics.push_str(&format!(
                    "    [child {stream}] could not read captured output: {error}\n"
                )),
            }
        }
        diagnostics
    }

    fn check_result(&self, name: &str, status: ExitStatus) {
        assert!(
            status.success(),
            "the private session test {name} failed: {status}\n{}",
            self.diagnostics()
        );
        assert!(
            self.0.path.join("entered").is_file(),
            "the child did not execute test {name}\n{}",
            self.diagnostics()
        );
    }
}

/// Re-runs the named libtest case in a child process with private HOME/XDG dirs (parent waits,
/// cleans up, returns `None`; child gets `Some(env)`).
/// Neither process mutates env vars after exec, keeping concurrent test threads safe.
pub fn isolated_test(category: &str) -> Option<TestEnvironment> {
    isolated(category, |_, _| {})
}

pub fn isolated_test_with(
    category: &str,
    prepare: impl FnOnce(&mut Command),
) -> Option<TestEnvironment> {
    isolated(category, |_, command| prepare(command))
}

/// Like [`isolated_test`], mounting a private tmpfs at [`TestEnvironment::volume`] (distinct
/// device, private mounts, invisible to host) in a new user+mount namespace between `fork` and
/// `exec`—the only safe point in a multi-threaded harness.
/// Drops capabilities on `exec` and fails upfront if unprivileged user namespaces are disallowed.
#[cfg(any(test, feature = "test-support"))]
pub fn isolated_test_on_a_volume(category: &str) -> Option<TestEnvironment> {
    isolated(category, |fixture, command| {
        let volume = fixture.0.path.join("volume");
        fs::create_dir(&volume).expect("create the private volume's mount point");
        command.env(ISOLATED_VOLUME, &volume);
        on_a_private_volume(command, &volume);
    })
}

fn isolated(
    category: &str,
    prepare: impl FnOnce(&SessionFixture, &mut Command),
) -> Option<TestEnvironment> {
    let current = std::thread::current();
    let name = current
        .name()
        .expect("an isolated test must be a named libtest case");
    if std::env::var_os(ISOLATED_TEST).as_deref() == Some(std::ffi::OsStr::new(name)) {
        let root =
            PathBuf::from(std::env::var_os(ISOLATED_ROOT).expect("the parent owns a session root"));
        let home = root.join("home");
        assert_eq!(std::env::var_os("HOME").as_deref(), Some(home.as_os_str()));
        let volume = std::env::var_os(ISOLATED_VOLUME).map(PathBuf::from);
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(root.join("entered"))
            .expect("the selected test enters its private session exactly once");
        return Some(TestEnvironment { root, home, volume });
    }
    let fixture = SessionFixture::new(category);
    let mut command = fixture.command(name);
    prepare(&fixture, &mut command);
    let status = fixture.run(&mut command);
    fixture.check_result(name, status);
    None
}

#[cfg(any(test, feature = "test-support"))]
fn on_a_private_volume(command: &mut Command, volume: &std::path::Path) {
    use rustix::mount::{MountFlags, MountPropagationFlags};
    use std::ffi::{CStr, CString};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::process::CommandExt;

    // Everything the child does between fork and exec is prepared here: it
    // may not allocate there, because another thread of this harness may have
    // held the allocator's lock at the moment of the fork.
    let account = fs::metadata("/proc/self").expect("read this process's own account");
    let users = format!("{0} {0} 1\n", account.uid()).into_bytes();
    let groups = format!("{0} {0} 1\n", account.gid()).into_bytes();
    let target = CString::new(volume.as_os_str().as_bytes()).expect("a mount point path");

    fn write_to(path: &CStr, bytes: &[u8]) -> std::io::Result<()> {
        let file = rustix::fs::open(
            path,
            rustix::fs::OFlags::WRONLY | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )?;
        if rustix::io::write(&file, bytes)? != bytes.len() {
            return Err(std::io::Error::from(std::io::ErrorKind::WriteZero));
        }
        Ok(())
    }

    let enter = move || -> std::io::Result<()> {
        // SAFETY: this runs in the forked child, which has one thread and
        // shares no descriptor table with anything, so leaving the parent's
        // namespaces cannot strand a descriptor another thread holds.
        unsafe {
            rustix::thread::unshare_unsafe(
                rustix::thread::UnshareFlags::NEWUSER | rustix::thread::UnshareFlags::NEWNS,
            )
        }?;
        write_to(c"/proc/self/setgroups", b"deny")?;
        write_to(c"/proc/self/uid_map", &users)?;
        write_to(c"/proc/self/gid_map", &groups)?;
        rustix::mount::mount_change(
            c"/",
            MountPropagationFlags::PRIVATE | MountPropagationFlags::REC,
        )?;
        rustix::mount::mount(
            c"tmpfs",
            target.as_c_str(),
            c"tmpfs",
            MountFlags::NODEV | MountFlags::NOSUID,
            c"size=4m,mode=0700",
        )?;
        Ok(())
    };
    // SAFETY: `enter` runs in the forked child before exec and only makes
    // system calls on memory prepared above; it touches no lock, no allocator
    // and no state another thread of the parent may have been changing.
    unsafe {
        command.pre_exec(enter);
    }
}

/// Trash placement keys on device ID, so volume tests require a distinct-device filesystem listed
/// in the child's mount table, writable by this account, and absent from the host's.
#[test]
fn a_private_volume_is_another_filesystem_that_only_the_child_sees() {
    use std::os::unix::fs::MetadataExt;
    let Some(environment) = isolated_test_on_a_volume("private-volume") else {
        let table = fs::read_to_string("/proc/self/mountinfo").unwrap();
        let scratch = crate::test_scratch_root("private-volume");
        assert!(
            !table.contains(scratch.to_str().unwrap()),
            "the child's volume reached this process's mount table"
        );
        return;
    };
    let volume = environment.volume.expect("the child has its volume");
    assert_ne!(
        fs::metadata(&volume).unwrap().dev(),
        fs::metadata(&environment.home).unwrap().dev(),
        "the volume is a filesystem of its own"
    );
    let table = fs::read_to_string("/proc/self/mountinfo").unwrap();
    let listed = table
        .lines()
        .find(|line| line.split(' ').nth(4) == volume.to_str())
        .expect("the child's mount table lists its volume");
    assert!(listed.contains(" - tmpfs "), "{listed}");
    let written = volume.join("written");
    seeddesk_atomic_file::write(&written, b"mine").unwrap();
    assert_eq!(
        fs::metadata(&written).unwrap().uid(),
        fs::metadata("/proc/self").unwrap().uid(),
        "the child writes on its volume as the account it runs as"
    );
}

#[test]
fn concurrent_private_sessions_leave_the_parent_environment_and_each_other_alone() {
    const VARIABLES: [&str; 11] = [
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_CONFIG_DIRS",
        "XDG_DATA_HOME",
        "XDG_DATA_DIRS",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "XDG_RUNTIME_DIR",
        "XDG_CURRENT_DESKTOP",
        ISOLATED_TEST,
        ISOLATED_ROOT,
    ];
    let current = std::thread::current();
    let name = current.name().unwrap();
    if std::env::var_os(ISOLATED_TEST).as_deref() == Some(std::ffi::OsStr::new(name)) {
        let environment = isolated_test("environment-probe").unwrap();
        for (variable, relative) in [
            ("HOME", "home"),
            ("XDG_CONFIG_HOME", "home/.config"),
            ("XDG_CONFIG_DIRS", "etc-xdg"),
            ("XDG_DATA_HOME", "home/.local/share"),
            ("XDG_DATA_DIRS", "share"),
            ("XDG_STATE_HOME", "home/.local/state"),
            ("XDG_CACHE_HOME", "home/.cache"),
            ("XDG_RUNTIME_DIR", "runtime"),
        ] {
            assert_eq!(
                std::env::var_os(variable).unwrap(),
                environment.root.join(relative)
            );
        }
        assert_eq!(std::env::var("XDG_CURRENT_DESKTOP").unwrap(), "SeedDesk");
        seeddesk_atomic_file::write(
            environment.home.join("written"),
            environment.root.as_os_str().as_encoded_bytes(),
        )
        .unwrap();
        // Both children must be alive together before either can finish. Pipes
        // carry the ordering; the test makes no wall-clock speed assertion.
        use std::io::{Read, Write};
        std::io::stdout().write_all(b"ready\n").unwrap();
        std::io::stdout().flush().unwrap();
        let mut release = [0];
        std::io::stdin().read_exact(&mut release).unwrap();
        return;
    }
    let before = VARIABLES.map(std::env::var_os);
    let first = SessionFixture::new("concurrent-session");
    let second = SessionFixture::new("concurrent-session");
    let roots = [first.0.path.clone(), second.0.path.clone()];
    assert_ne!(roots[0], roots[1]);
    use std::io::{BufRead, Write};
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt captures a child's output, read after it exits
    let mut left = first
        .command(name)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(fs::File::create(first.0.path.join("stderr")).unwrap())
        .spawn()
        .unwrap();
    let left = crate::child::ReapChild(&mut left);
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt captures a child's output, read after it exits
    let mut right = second
        .command(name)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(fs::File::create(second.0.path.join("stderr")).unwrap())
        .spawn()
        .unwrap();
    let right = crate::child::ReapChild(&mut right);
    for child in [&mut *left.0, &mut *right.0] {
        let mut output = std::io::BufReader::new(child.stdout.take().unwrap());
        loop {
            let mut line = String::new();
            assert_ne!(
                output.read_line(&mut line).unwrap(),
                0,
                "child exited before readiness"
            );
            if line.trim_end().ends_with("ready") {
                break;
            }
        }
        // Retain the pipe while libtest writes its final result.
        child.stdout = Some(output.into_inner());
    }
    assert_eq!(before, VARIABLES.map(std::env::var_os));
    for child in [&mut *left.0, &mut *right.0] {
        child.stdin.take().unwrap().write_all(b"+").unwrap();
        assert!(child.wait().unwrap().success());
    }
    for root in &roots {
        assert_eq!(
            fs::read(root.join("home/written")).unwrap(),
            root.as_os_str().as_encoded_bytes()
        );
    }
    drop(left);
    drop(right);
    drop(first);
    drop(second);
    assert!(roots.iter().all(|root| !root.exists()));
    assert_eq!(before, VARIABLES.map(std::env::var_os));
}

#[test]
fn failed_private_session_is_reaped_and_its_files_are_removed_during_unwind() {
    let current = std::thread::current();
    let name = current.name().unwrap();
    if std::env::var_os(ISOLATED_TEST).as_deref() == Some(std::ffi::OsStr::new(name)) {
        let environment = isolated_test("failing-session").unwrap();
        seeddesk_atomic_file::write(environment.home.join("before-failure"), b"owned").unwrap();
        panic!("a settings assertion failed inside its private session");
    }
    let fixture = SessionFixture::new("failing-session");
    let root = fixture.0.path.clone();
    // This probe owns its failure text; an ambient full backtrace must not
    // displace the sentinel from the deliberately bounded diagnostic tail.
    let mut command = fixture.command(name);
    command
        .env("RUST_BACKTRACE", "0")
        .env("RUST_LIB_BACKTRACE", "0");
    let status = fixture.run(&mut command);
    assert!(!status.success());
    assert_eq!(
        fs::read(fixture.0.path.join("home/before-failure")).unwrap(),
        b"owned"
    );
    let result = std::panic::catch_unwind(move || {
        fixture.check_result(name, status);
    });
    let error = result.expect_err("the parent propagates its child's failed assertion");
    let detail = error.downcast_ref::<String>().unwrap();
    assert!(detail.contains("a settings assertion failed inside its private session"));
    assert!(!root.exists());
}

#[test]
fn a_successful_child_that_never_entered_the_selected_test_is_refused_and_removed() {
    let fixture = SessionFixture::new("missing-session-test");
    let root = fixture.0.path.clone();
    let name = "a_test_that_is_not_in_this_executable";
    let status = fixture.run(&mut fixture.command(name));
    assert!(status.success(), "libtest accepts an empty exact selection");
    let result = std::panic::catch_unwind(move || fixture.check_result(name, status));
    let error = result.expect_err("exit status alone cannot prove the test body ran");
    let detail = error.downcast_ref::<String>().unwrap();
    assert!(detail.contains("the child did not execute test"));
    assert!(detail.contains("[child stdout] running 0 tests"));
    assert!(!root.exists());
}

#[cfg(test)]
fn assert_private_output_is_owned(fail: bool) {
    const PROBE: &str = "SEEDDESK_PRIVATE_OUTPUT_PROBE";
    let current = std::thread::current();
    let name = current.name().unwrap();
    if std::env::var_os(PROBE).as_deref() == Some(std::ffi::OsStr::new(name)) {
        let Some(_environment) = isolated_test("child-output") else {
            return;
        };
        use std::io::Write;
        for (label, mut stream) in [
            ("stdout", Box::new(std::io::stdout()) as Box<dyn Write>),
            ("stderr", Box::new(std::io::stderr()) as Box<dyn Write>),
        ] {
            // More than a pipe buffer: output ownership must not depend on a
            // parent draining a pipe before it can wait for the child.
            stream.write_all(&vec![b'x'; 128 * 1024]).unwrap();
            write!(
                stream,
                "\nchild-{label}-tail\n\ntest {name} ... ok\r\ntest {name} ... ok\rtest {name} ... ok\n"
            )
            .unwrap();
            stream.flush().unwrap();
        }
        assert!(!fail, "useful child failure detail");
        return;
    }

    // Model the real parent libtest executable, including its captured failure
    // report. Only that executable may publish a result for this test name.
    let fixture = SessionFixture::new("parent-output");
    let mut command = Command::new(std::env::current_exe().unwrap());
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt captures a child's output, read after it exits
    command
        .args(["--exact", name, "--test-threads=1"])
        .env(PROBE, name)
        // Bound the probe's generated failure text, including the outer
        // libtest report. Production children retain the caller's settings.
        .env("RUST_BACKTRACE", "0")
        .env("RUST_LIB_BACKTRACE", "0")
        .env_remove(ISOLATED_TEST)
        .env_remove(ISOLATED_ROOT)
        .stdout(fs::File::create(fixture.0.path.join("stdout")).unwrap())
        .stderr(fs::File::create(fixture.0.path.join("stderr")).unwrap());
    let status = fixture.run(&mut command);
    assert_eq!(status.success(), !fail);
    let output = ["stdout", "stderr"]
        .map(|stream| fs::read_to_string(fixture.0.path.join(stream)).unwrap())
        .join("\n")
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let result_prefix = format!("test {name} ... ");
    let results: Vec<_> = output
        .lines()
        .filter_map(|line| line.strip_prefix(&result_prefix))
        .collect();
    assert!(
        results == [if fail { "FAILED" } else { "ok" }],
        "only the parent may publish the test result; found {} candidate records",
        results.len()
    );
    if fail {
        assert!(
            output.len() < 32 * 1024,
            "child diagnostics must be bounded"
        );
        assert!(output.contains("useful child failure detail"));
        for stream in ["stdout", "stderr"] {
            assert!(output.contains(&format!("[child {stream}] child-{stream}-tail")));
            assert!(output.contains(&format!("[child {stream}] [earlier output omitted]")));
        }
    } else {
        assert!(!output.contains("child-stdout-tail"));
        assert!(!output.contains("child-stderr-tail"));
    }
}

#[test]
fn successful_private_output_cannot_publish_parent_results() {
    assert_private_output_is_owned(false);
}

#[test]
fn failed_private_output_cannot_impersonate_a_successful_parent_result() {
    assert_private_output_is_owned(true);
}

#[test]
fn directories_are_independent_and_removed_on_return_or_unwind() {
    let first = Directory::new("fixture-ownership");
    let second = Directory::new("fixture-ownership");
    assert_ne!(first.path, second.path);
    seeddesk_atomic_file::write(first.path.join("kept"), b"first").unwrap();
    let second_path = second.path.clone();
    drop(second);
    assert!(!second_path.exists());
    let third = Directory::new("fixture-ownership");
    let third_path = third.path.clone();
    let result = std::panic::catch_unwind(move || {
        let _owned = third;
        panic!("a fixture assertion failed");
    });
    assert!(result.is_err());
    assert!(!third_path.exists());
    assert_eq!(fs::read(first.path.join("kept")).unwrap(), b"first");
}

/// A test executable nothing manages writes under the temporary directory,
/// which outlives it: the last test directory of a category, and of the
/// process, takes the directories above it along.
#[test]
fn the_last_directory_of_a_category_removes_the_category_and_process_directories() {
    let first = Directory::new("emptied-on-drop");
    let second = Directory::new("emptied-on-drop");
    let category = first.path.parent().unwrap().to_owned();
    let process = category.parent().unwrap().to_owned();
    assert_eq!(category, crate::test_scratch_root("emptied-on-drop"));
    assert_eq!(
        process.file_name().unwrap(),
        std::process::id().to_string().as_str()
    );
    // Another category keeps the process directory, as another test's would.
    let other = Directory::new("emptied-on-drop-other");
    drop(first);
    assert!(
        category.is_dir(),
        "a category another directory is in is kept"
    );
    drop(second);
    assert!(!category.exists(), "an emptied category is removed");
    assert!(
        process.is_dir(),
        "a process directory another category is in is kept"
    );
    let other_category = other.path.parent().unwrap().to_owned();
    drop(other);
    assert!(!other_category.exists());
    let scratch = scratch_directory("emptied-on-drop", "named");
    assert_eq!(scratch, category.join("named"));
    assert!(scratch.is_dir());
    remove_scratch(&scratch);
    assert!(!category.exists());
}

#[test]
fn access_is_restored_before_an_unwinding_fixture_is_removed() {
    use std::os::unix::fs::PermissionsExt;
    let directory = Directory::new("fixture-permissions");
    let original = fs::metadata(&directory.path).unwrap().permissions().mode();
    let result = std::panic::catch_unwind(|| {
        let _restricted = Permissions::set(&directory.path, 0o000);
        panic!("a permission assertion failed");
    });
    assert!(result.is_err());
    assert_eq!(
        fs::metadata(&directory.path).unwrap().permissions().mode(),
        original
    );
    seeddesk_atomic_file::write(directory.path.join("accessible"), b"restored").unwrap();
}

#[test]
fn a_file_written_below_a_test_directory_brings_its_directories_with_it() {
    let directory = Directory::new("fixture-files");
    directory.write("proc/1/stat", "1 (init) S");
    assert_eq!(
        fs::read_to_string(directory.join("proc/1/stat")).unwrap(),
        "1 (init) S"
    );
    directory.write("proc/1/stat", b"rewritten");
    assert_eq!(
        fs::read(directory.path.join("proc").join("1").join("stat")).unwrap(),
        b"rewritten"
    );
    let path = directory.path.clone();
    drop(directory);
    assert!(!path.exists(), "and goes with the directory");
}
